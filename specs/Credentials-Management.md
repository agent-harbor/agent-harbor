<!-- cspell:ignore promax claudeai gpgsign signingkey Theil winsorize winsorized lognormal backtest backtested newsvendor deadband deadbanded achievability Achievability backtests Winsorize Winsorized mathrm mathbf textstyle infty unigrams bigrams multiset statelessly quantiles unregisters Levenberg Marquardt Kass Raftery JASA -->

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
- [Vault-Account-Registry.md](Vault-Account-Registry.md) — the approved design that makes the
  vault the one registry of every account, held logins included
  ([§ Vault Account Registry](#vault-account-registry), `VAR-AREQ1`), and its revision
  [Vault-Account-Credentials.md](Vault-Account-Credentials.md), which lists each account with the
  credentials minted in it so several devices can use one account (`VAR-AREQ2`).
- [Account-Selection-Test-Strategy.md](Account-Selection-Test-Strategy.md) - the proposed test strategy for
  the account-selection algorithms (simulator, oracles, properties, scenario catalog, mutation gate).
- **Canonical per-agent detail** (each agent's native credential files, auth modes, headless token)
  lives in `specs/3rd-Party-Agents/<Agent>.md` §Credentials; the docs above are
  cross-cutting _views_ over those per-agent homes.

## Architecture

**No Prometheus requirement (operator, 2026-12-04, relayed by the selection-and-accounts
manager).** Agent Harbor must not require Prometheus. Every product behaviour in this spec, from
selection, admission and the limits it reads to the plan-worth weights, works from what the hub
and the proxy record themselves (the hub's database and the proxy host's own files). An external
store such as Prometheus may be used to make something faster or cheaper, never as the only
source of a behaviour. The analyses this spec runs on the fleet's Prometheus (the probes, the
experiments and the baselines below) are research done by the team on one deployment, not
something a deployment needs.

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

The `accounts.toml` file maintains account registry with user-friendly names, automatically derived aliases, and per-account encryption settings. Account uniqueness is determined by the (name, agent) pair, allowing the same name to be reused across different agents.

Agent Harbor rewrites `accounts.toml` whenever the registry changes (`add`, `remove`, `set`, custody changes, and, since the vault became the account registry (VAR-AREQ1, [Vault-Account-Credentials.md § Local registry](Vault-Account-Credentials.md#local-registry)), every `sync`, `push` or `pull` that changes the device's view of the vault: the `[[accounts.credentials]]` and `[accounts.vault]` tables). A rewrite keeps every value but not comments or hand-made layout, so a setting written by hand (a holder record, `models`, policy weights) must be a key, not a comment.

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

### Under a test run

The OS keyring (the macOS login Keychain, the Windows Credential Manager, the
Linux Secret Service) belongs to the user's session, and a test's temporary
`HOME` or `AH_HOME` does not isolate it. A test that reads it takes the
developer's own login; one that writes it leaves items behind in it. So, under
a test run (`NEXTEST`, `AH_TEST_HARNESS` or a non-empty `AH_TEST_SUITE_RUN_ID`,
the markers of `ah_domain_types::test_harness::under_test_run_with`), no Agent
Harbor process touches the OS keyring:

- Code that keeps a secret uses its file store under the test's `AH_HOME`
  instead: the chat-history and daemon database keys their key file, the
  Linux proxy CA its `ca-key.pem`, Extensions sessions their session file
  store, Claude login rotation the credentials file.
- Code that reads an agent's login from the keyring (Claude, Antigravity,
  Cursor, Goose imports; a browser's Safe Storage password) finds nothing
  there and falls through to the agent's credential files, as on a host with
  no keyring.
- Code that has no file store (enrolling the vault's OS-keychain unlock, the
  macOS proxy CA key) fails, and the error says why: "refused under a test
  run: the OS keyring is the developer's own".

The refusal is decided in one place for each keyring backend: installing the
process-wide native `keyring_core` store (`ah_vault::install_native_keystore`,
which every vault, chat-history, proxy CA and Extensions use passes through),
the agents' keyring reader (`ah_agents::os_keyring::SystemKeyring`), the proxy
CA store factory (`ah_proxy_ca_custody::os_store`), and the few direct
`security` and Secret Service reads. Two variables lift it, each only for the
process that sets it:

- `AH_TEST_OS_KEYRING=1`: a test that exercises a keyring backend itself.
- `AH_TEST_ISOLATED_OS_STORE=1`: a harness that gave the process a private
  store (a login Keychain in the test's own `HOME`, a Secret Service on a
  private session bus), which is the test's own, not the developer's.

No harness exports either variable to a whole suite.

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

# Add a Meta API key for Muse Code, read from stdin (or typed without echo)
ah credentials add muse meta-key < meta-api-key.txt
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
- **Muse Code**: no login flow runs. `ah credentials add muse NAME` stores a **Meta API key**,
  read as one line from stdin or, on a terminal, typed without echo (CRED-AREQ11); never from an
  argument or the environment. It is stored as Muse's own `{"api_key": …}` entry, a static key
  sealed for every device of the vault, and `ah muse` projects it into the launch home's
  `.config/muse/auth.json`. A Meta-account login is imported (`ah credentials import muse`), not
  added. See [Credential-Automation.md](Credential-Automation.md) CRED-AREQ14.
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

**The kind is preserved.** `reauth` chooses its acquirer by the credential kind the account holds
([Credential-Automation.md](Credential-Automation.md), "Credential Kinds and Multi-Executor Sync
Strategy"), not only by its agent, and the registry entry and the stored payload record the same
kind after every outcome:

- A Claude account holding a **setup token** (`LongLivedIssuedToken`, the narrow `user:inference`,
  one-year `CLAUDE_CODE_OAUTH_TOKEN`) is **re-minted as a setup token** through the code path of
  `ah credentials mint --provider claude` (`claude setup-token`, the same store step). The account
  keeps its name, id, aliases, shared path and kind; the old token is replaced only after the new one
  parsed. `--claude-bin` names the binary.
- Replacing a setup token with a **regular Claude login** (a rotating, executor-scoped credential
  that every other holder invalidates) is a kind change and is never silent. `--method web` on a
  setup-token account, and any other route to the regular login, is refused before anything is
  driven unless `--allow-kind-change` is given; the refusal names the kind and says how to re-mint
  a setup token. With the flag, a warning naming both kinds is written to stderr first, and the
  registry then records the kind of the login that was stored.
- Every other account re-runs its agent's login; the registry records the kind of the login that
  was stored (an executor-scoped login is `rotating-token`), never a stale label.
- A mint or login that fails, is cancelled (Ctrl-C), or yields no token stores nothing: the
  credential file and the registry entry are unchanged. Each of the missing binary, the failed
  exit, the cancellation, a missing token and a refused kind change has its own error message.
- No token appears in any output: the teed `claude setup-token` output shows the consent URL and
  instructions with the minted token replaced.

See [Account-Onboarding.md](Account-Onboarding.md) for `ah accounts add claude --method
setup-token`, which mints the first token.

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

# Import Muse Code's login from ${XDG_CONFIG_HOME:-~/.config}/muse/auth.json,
# or from a file of its own
ah credentials import muse work
ah credentials import muse work --secret-file "$D/config/muse/auth.json"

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
- **Muse Code**: Reads Muse's file-backend `auth.json`: `$XDG_CONFIG_HOME/muse/auth.json` when
  `XDG_CONFIG_HOME` is absolute, otherwise `~/.config/muse/auth.json`, or the file
  `--secret-file` names. It stores the `providers.meta` entry verbatim: a Meta API key (static,
  sealed for every device) or a Meta-account login (`mechanism: "oauth"` with `obtained_via`),
  which stays on this device, single holder, until the measurement of CRED-AREQ14 shows that
  sharing it is safe. Any `schema_version` but 1, and an entry of another shape, are refused. The
  source file is only read: its contents, mode and mtime are unchanged. Muse's Keychain item
  (macOS default) and Secret Service item are not read (their names are unknown, Muse.md Q5);
  when no file login is found the import is refused with the command that signs Muse in once
  more into a temporary file, leaving the existing login untouched, and imports it:

  ```bash
  D=$(mktemp -d) && \
    XDG_CONFIG_HOME="$D/config" XDG_DATA_HOME="$D/data" XDG_CACHE_HOME="$D/cache" TBH_CREDENTIAL_BACKEND=file muse login && \
    ah credentials import muse NAME --secret-file "$D/config/muse/auth.json"; \
    rm -r "$D"
  ```

  `--secret-file` is refused with any other agent. See
  [Credential-Automation.md](Credential-Automation.md) § Muse Code: an API key and a
  Meta-account login.

**Key-first onboarding for coding-plan providers (🚧 proposed).** Kimi, GLM and MiniMax token plans
authenticate with a static key or a long-lived issued token, so the proposed onboarding is key-first:
probe the key against the provider, then seal it into the vault once so the existing credential sync
makes it available fleet-wide. No such probe-then-seal command exists yet; the related fleet
account policy is only drafted (FP0) on the local-only branch `feat/subscription-model` (not pushed). See M26 in
`milestones/Credential-Automation.milestones.org`.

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

Steps 2 and 3, and a continuation's re-bound account, are preferences: an
account known to be at a usage limit is skipped by them while another account
is free, and every strategy skips it too. Only step 1 (`--account`) uses it,
with a warning
([§ Accounts known to be at a limit](#accounts-known-to-be-at-a-limit)).

A launch with `--home-isolation host` and no `--account` never reaches step 4,
whatever its stdin is: it chooses among the agent's active accounts with the
selection policy (`balanced`, which `auto` also names, unless another strategy is configured) or, with none,
keeps the agent's own login. See
[Stored accounts with the host HOME](#stored-accounts-with-the-host-home).

The TUI and WebUI launch surfaces make step 1 and the strategy a choice in the [account picker](#account-picker) ([ACCP-AREQ2](#accp-areq2)): an account is `--account`, an Auto entry is `--accounts-strategy`.

**Note**: The `--agent` flag is required to specify which agent type to use. The `--account` flag selects a specific account within that agent type.

**Every mode selects (approved 2026-11-12 by Zahary Karadjov).** This
selection is not a launcher step. It is orthogonal to the running mode: before
Agent Harbor starts any third-party agent process, the TUI and CLI launchers,
the ACP client, an ACP server and a REST or daemon task all run it, and record
the choice on the session. In remote mode the proxy host chooses
([Remote proxy accounts](#remote-proxy-accounts)); otherwise the local policy
chooses as for a host-home launch without `--account`
([Stored accounts with the host HOME](#stored-accounts-with-the-host-home))
and the account is projected into the agent's environment. A launch path that
starts an agent process without passing through this selection is a defect.
For an ACP adapter the agent whose accounts are chosen among is the agent it
bridges to: the ACP client (`--agent acp`) selects among its bridged agent's
accounts. What an ACP server does, including keying its adapter processes by
(agent, account), where an access-point session's account is recorded, and
the operator's `--account` pin of `ah agent access-point` that makes every
session use one named account and never another (approved 2026-11-17 by Zahary Karadjov), is
[ACP.md § Credentials](ACP.md#credentials). A REST or daemon task reaches the
selection because its executor starts the agent with `ah <agent>`, which runs
it.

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
launch whose endpoint is set explicitly (`--llm-api` or the agent's own
base-URL variable) is wrapped too and keeps that endpoint: capture forwards its
traffic there. A launch given `--llm-api-proxy-url` is captured by that proxy
and not wrapped
([LLM Request Capture § When capture runs](LLM-Request-Capture.md#when-capture-runs-the-default-and-the-opt-outs)).

#### Placeholder credentials and interactive Claude Code

An interactive Claude Code stops at "Detected a custom API key in your
environment … Do you want to use this API key?" (default "No") whenever
`ANTHROPIC_API_KEY` holds a key whose last 20 characters are not in
`customApiKeyResponses.approved` of the global configuration it reads
(`~/.claude.json`, or `$CLAUDE_CONFIG_DIR/.claude.json`; Claude Code 2.1.300).
It asks about no other credential form. A launch with the caller's own HOME
(`--home-isolation host`, as the fleet launches agents) reads the user's own
`~/.claude.json`, which Agent Harbor never writes, so approving the key there is
not an option, and relocating `CLAUDE_CONFIG_DIR` would take the user's
settings, history and projects away from the session. Therefore:

- **A placeholder** (remote LLM proxy mode's `ah-proxy-managed`, the custom
  `--llm-api` placeholder) reaches Claude Code as `ANTHROPIC_AUTH_TOKEN`, never
  as `ANTHROPIC_API_KEY` (`CredentialRole::placeholder_vars`). Claude Code sends
  it as `Authorization: Bearer` in the same API-billing mode and does not ask.
  The remote proxy drops every account-bound header (`authorization` and
  `x-api-key` alike) before it adds the account's, so what the provider sees is
  unchanged. This holds for host-home and isolated launches, with request
  capture on or off.
- **A placeholder for a subscription** is presented as one. When the remote
  proxy's account is a claude.ai login it holds, the device's Claude Code runs
  on a placeholder `.credentials.json` in a session-scoped
  `CLAUDE_SECURESTORAGE_CONFIG_DIR`. When the account is a static subscription
  token (a setup token, decision Q99), it runs on the placeholder in
  `CLAUDE_CODE_OAUTH_TOKEN`, with `ANTHROPIC_AUTH_TOKEN` removed. Either way
  Claude Code runs in subscription mode: no "API Usage Billing" label, and no
  notice that claude.ai connectors are disabled because another auth source
  takes precedence over the user's claude.ai login. `ANTHROPIC_AUTH_TOKEN`
  stays for the placeholders of an API-key account and of a custom
  `--llm-api` endpoint, whose sessions are API usage
  ([Remote-LLM-Proxy-Placeholder-Logins.md](Remote-LLM-Proxy-Placeholder-Logins.md#what-the-devices-agent-sees)).
- **A configured key** (`--llm-api-key`, a preset key, an API-key account) is a
  real Anthropic API key and stays in `ANTHROPIC_API_KEY`. In an isolated launch
  the AH-owned session `.claude.json` approves it the way Claude Code records an
  approval itself (the key's last 20 characters). With the caller's own HOME it
  asks once, exactly as Claude Code does for a key the user exports.
- **An operator-exported credential** is untouched (precedence 2 above).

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
  active accounts. The prompting `default` strategy is replaced by `balanced` (`auto`) for
  this choice; a configured `round-robin` or `highest-limit` applies as
  configured. The governed repositories' LLM policy narrows the candidates,
  and when it leaves none the launch is refused with the policy error.
  An account known to be at a limit is not chosen while another is free,
  whichever step would have named it, and a limit met at start moves a
  one-shot launch to the next account
  ([§ Accounts known to be at a limit](#accounts-known-to-be-at-a-limit),
  [§ A limit met at start](#a-limit-met-at-start); FC10).
- It is **never** chosen by prompting. The interactive "Select account" picker
  of [Account Selection](#account-selection-in-ah-agent-start) does not run for
  a host-home launch, whatever its stdin is. A wrapper commonly gives `ah` a
  pseudo-terminal (the fleet's tmux launcher does), so a terminal on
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
- The same choice is made, in every mode, for an agent process that is not a
  launcher's (approved 2026-11-12 by Zahary Karadjov): an ACP server's adapter
  is chosen for and projected exactly as a host-home, unsandboxed,
  non-interactive launch of the agent the adapter bridges to
  ([ACP.md § Credentials](ACP.md#credentials)); an access point given an
  operator's `--account` pin chooses for it as that launch with `--account`
  ([ACP.md § An operator's account pin](ACP.md#an-operators-account-pin),
  approved 2026-11-17 by Zahary Karadjov). Claude's claude.ai login is
  handed to an adapter as `ANTHROPIC_AUTH_TOKEN` (refreshed first when it has
  expired), since an adapter does not read `AH_CLAUDE_CREDENTIALS_JSON_FILE`.

When the agent has no active account in the registry, the agent keeps its own
login, as it would run without Agent Harbor: its native files in the caller's
HOME, its keyring, or the caller's exported variables. Agent Harbor adds none
of its own; in particular the managed home's stored `claude setup-token` is not
given to a host-home Claude launch. This fallback exists for agents whose
logins still stay per host, which in practice means Codex and Grok when they
have no registry account. The same fallback applies, whatever the registry
holds, to an agent that has no host-home carrier yet (below), since it cannot
be given a projected account.
With `--llm-api-proxy-url`, the proxy session uses whichever credential was
chosen. When the agent keeps its host login and the session's governed
repositories restrict LLM providers or accounts, the launch is refused with
the policy error and asks for a permitted `--account`, because a host login
cannot be attributed to a permitted account.

**With `--account`, the account is projected without touching the HOME.**
The credential travels in the agent's environment, or in an AH-owned config
directory whose only own file is the auth file the agent reads:

| Agent    | Account kind             | Carrier                                                                                                                                  |
| -------- | ------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------- |
| claude   | setup token              | `CLAUDE_CODE_OAUTH_TOKEN`                                                                                                                |
| claude   | claude.ai OAuth          | `ANTHROPIC_AUTH_TOKEN`, from the projected file named by `AH_CLAUDE_CREDENTIALS_JSON_FILE`                                               |
| codex    | ChatGPT login or API key | `CODEX_HOME`: the account's `auth.json`, the caller's other entries linked (Q109); an API key is also `OPENAI_API_KEY` / `CODEX_API_KEY` |
| grok     | API key or login         | `GROK_HOME` naming a directory holding the account's `auth.json`; an API key also travels as `XAI_API_KEY`                               |
| opencode | provider API keys        | `OPENCODE_AUTH_CONTENT`: the account as OpenCode's `auth.json` content, which OpenCode reads instead of its `auth.json`                  |
| amp      | access token             | `AMP_API_KEY`                                                                                                                            |
| agy      | Google login             | `HOME` (and `GEMINI_DIR`) naming a mirror of the caller's HOME whose `.gemini` holds the account's two token files and keyring markers   |

Claude Code keeps the caller's HOME and configuration. Grok runs with the
projected config directory, so for that launch it does not see the caller's
`~/.grok` configuration and sessions; anything it writes there is discarded
with the directory (see below). Codex keeps the caller's configuration too
(decision Q109, below). A Codex launch routed to a
custom endpoint (`--llm-api`, `--llm-api-proxy-url`) keeps the adapter's own
API-key home instead, and the account travels as the key or through the
proxy. OpenCode and Amp keep the caller's HOME and configuration; only the
credential is the account's.

**Codex keeps the caller's settings and hooks (decision Q109, 2026-10-31).**
Codex reads its login and its configuration from one `CODEX_HOME`, so a
directory holding only the account's `auth.json` ran Codex without the
caller's `config.toml` (model, profiles, MCP servers, `[projects]` trust,
`[hooks]`) and `hooks.json` (HL18 of the host-home launch milestones). The
projected `.codex` therefore links every entry of the caller's Codex
directory (an exported `CODEX_HOME`, else `~/.codex`) except `auth.json` and
files named after it, which are the account's (0600, never a link; a link
found there is removed before the login is written). This is the layout of a
held-login session directory
([Placeholder logins](Remote-LLM-Proxy-Placeholder-Logins.md#what-the-devices-agent-sees)),
and it follows the same decisions:

- The trust the caller recorded for its own hooks is keyed by the paths of
  the caller's files, so it is carried onto the projection's paths, hashes
  unchanged, in the session-flags layer
  ([3rd-Party-Agents/Codex.md § Hook trust follows a relocated `CODEX_HOME`](3rd-Party-Agents/Codex.md#hook-trust-follows-a-relocated-codex_home),
  decision Q101): no hooks review for a hook the caller trusted, and a new or
  changed hook still needs one.
- Agent Harbor writes nothing through the links. What Codex itself writes
  through them lands in the caller's files, as it would in a host-home launch
  without an account: its sessions and history, and an edit it makes to
  `config.toml` (a project the user trusts, a model the user saves, Codex
  0.165's own `[tui]` notice state; Codex follows a linked `config.toml` to
  its target, `codex-rs/core/src/config/edit.rs`,
  `resolve_symlink_write_paths`). Codex
  never writes its login there: `auth.json` is the projection's own file,
  re-imported into the account on a refresh. An entry Codex creates that
  the caller's directory did not have is discarded with the projection.
- Rejected: copying `config.toml` (an isolated home's choice), which would
  discard the user's edits and keep a stale copy for every concurrent
  launch of the account; and running Codex on the caller's `CODEX_HOME`
  with the login elsewhere, which Codex cannot do.

A caller whose `config.toml` sets `cli_auth_credentials_store = "keyring"`
makes Codex read its login from the OS keyring under a key derived from the
projection's path, which holds nothing, so such a launch is not signed in;
the projection does not override the setting.

agy reads its login only under `$HOME/.gemini` (its CLI stack's
`<data root>/antigravity-oauth-token` and its login and language-server
stack's `jetski-standalone-oauth-token`; neither follows `GEMINI_DIR`, and
agy 1.3.5 has no other variable for them, checked by running it) and from
the OS keyring (service `gemini`, account `antigravity`), which it prefers to
both files. The CLI stack's data root is `antigravity-cli` unless agy's
`--app_data_dir` names another: wrappers pass `--app_data_dir=antigravity`
to share the Antigravity app's conversations (the fleet's launches do), and
agy 1.3.5 then reads its login from `~/.gemini/antigravity/` and asks for a
browser sign-in when only `antigravity-cli` holds it (measured with a real
stored account, HL13). So a host-home agy launch with a stored account runs
with a `HOME` of its own, `home/` inside the account's projection directory,
that mirrors the caller's: every entry of the caller's HOME is a symbolic
link to it, except `.gemini`, which is a real directory linking every entry
of the caller's `~/.gemini` (and of its `cache` and of each data root
`antigravity-cli`, `antigravity` and `antigravity-ide` and its `cache`)
except the token files, which hold the account (0600: the login stack's and
the CLI stack's in each of those data roots), the keyring-unavailable
markers (the login stack's and each data root's), which are fresh, so agy
neither reads nor writes the keyring. Another `--app_data_dir` is refused
for a one-shot launch
([direct-launchers.md § One-shot launches fail fast](CLI/direct-launchers.md#one-shot-launches-fail-fast)).
A host-home agy launch, with or without an account, gets no settings or
onboarding state from Agent Harbor: agy runs with the caller's own
([3rd-Party-Agents/AntiGravity.md](3rd-Party-Agents/AntiGravity.md)). The launcher refreshes the markers
every ten minutes while it waits for agy. agy and the commands it runs see
the caller's files through the links. Nothing is written to the caller's agy
login: its token files and its keyring entry. When the last launch using the
directory ends, what agy created in the mirror's real directories (new
entries of HOME, of `~/.gemini` and of its data roots, such as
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
then failed with "no login found" although the registry held an account.)

**A sandboxed host-home launch chooses, takes `--account` and projects like an
unsandboxed one** (operator ruling, 2026-12-07: "(a) is the GENERAL rule. Every
sandboxed host-home launch selects a stored account by the policy, as an
unsandboxed one does, and `--account` is accepted there"; the operator,
2026-12-07: "Regular runs of the third-party agent harnesses can access their own
credentials files. These are expiring credentials. They are not a big prize for an
attacker"). The account is projected into its projection home as above, and
reaches the agent by the carrier in the table:

- **Carried in the environment** (Claude's setup token and claude.ai login,
  OpenCode, Amp). Agent Harbor reads the projected file itself, before the
  sandbox starts, and hands the agent only the variable; for a claude.ai login
  it refreshes an expired token first and passes the access token as
  `ANTHROPIC_AUTH_TOKEN`. Nothing inside the sandbox reads the projection home.
- **Carried in a directory the agent reads** (Codex's `CODEX_HOME`, Grok's
  `GROK_HOME`, agy's `HOME` mirror). The launch's own projection home, and no
  other, is readable and writable inside the sandbox: the agent refreshes its
  login there, and a rotating refresh token must land where the launch
  re-imports it. Every other projection home stays hidden: the projection root
  is withheld from the sandbox and only the launch's home is carried through it
  (on Linux a bind of that one directory; on macOS a Seatbelt allowance for that
  one subpath under a denial of the root).

**Cleanup is the launcher's.** A host-home launch holding a projection never
replaces itself with its agent: sandboxed or not, the launcher waits for the
agent, re-imports what the agent refreshed and releases the home when it exits.
A launch nobody waits on (its launcher killed) leaves a registration whose
process is gone; the next host-home launch reclaims it, re-importing the
refresh and deleting the home, as for an unsandboxed launch
([§ above](#stored-accounts-with-the-host-home)).

**A hardened option, not taken.** An interposer could serve only the projected
file to the agent and nothing else. Today it would not help: Claude Code never
reads the file (Agent Harbor does, outside the sandbox), the shim that reaches
an agent's own process is the command-trace shim, which does not hook file
access, and on macOS dyld drops the injection for the hardened-runtime `claude`
binary. Building it would cost a single-path open/read/stat hook with an
fd consistent under `fstat`, handling of the agent's rewrite on refresh, and
keeping it out of child processes (estimated 500-900 lines in the shim crate
plus wiring), and it would work only for dynamically linked agents on Linux
and Windows.

_Approved 2026-12-07 by ZK (sandboxed host-home accounts, v2)._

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

> 🚧 **Changing (UCP-Q1, UCP-Q4, decided 2026-11-03).** The start-up
> credential of a remote-mode session is chosen per agent and version by
> the rules of
> [ACS-AREQ1](3rd-Party-Agents/Credential-Switching.md#acs-areq1-the-proxy-touches-an-agents-auth-headers-only-where-that-agents-version-allows-it):
> Claude Code is to start with a real login prepared on the device, and the
> proxy's substitution described below remains only where a source study or
> a blessing allows it
> ([Unified-Capture-Path.md § Decisions](Unified-Capture-Path.md#decisions),
> [Credential-Substitution-Review.md](3rd-Party-Agents/Credential-Substitution-Review.md)).
> Until ACS-M2 the substitution runs as described.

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
   carries a refresh token, except the kinds below.

   ✓ **agy's and Gemini CLI's Google logins.** An agy `consumer` login and a
   Gemini CLI "Sign in with Google" login (`oauth_creds.json`) are served
   without custody, because Google refresh tokens do not rotate and `ah credentials
push` syncs it by default
   ([Credential-Automation.md](Credential-Automation.md#credential-kinds-and-multi-executor-sync-strategy)):
   the proxy refreshes its access token itself, keeps it in memory and never
   rewrites the key file, whatever kind the account records
   ([Remote-LLM-Proxy-Google-Logins.md](Remote-LLM-Proxy-Google-Logins.md),
   decisions Q32, Q48 and Q51). The agent's OAuth client is recorded with
   the login by `ah credentials add` / `import` on any store, from the agent
   installed there, and travels with the login when it is pushed; `pull` on
   the proxy's store records a missing one from the agent installed on the
   proxy host. Agent Harbor carries no client secret. The
   device's agent runs with a placeholder login, whose refresh (and, for
   Gemini CLI, token-info check) the proxy answers.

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

   ✓ **Goose, Qwen Code and Copilot CLI accounts** (G9, decisions Q53-Q55 and Q57,
   [Remote-LLM-Proxy-Goose-Qwen-Copilot.md](Remote-LLM-Proxy-Goose-Qwen-Copilot.md)).
   A Goose account is one key of an API-key provider (`openai`, `anthropic`,
   `google`, `xai`, `openrouter`) and a Qwen Code account a key and its
   endpoint (DashScope, the Coding Plan or OpenAI); the proxy presents each on
   that provider's or endpoint's host only, and the device's agent runs that
   provider or endpoint with the placeholder key; Goose's ChatGPT and SuperGrok
   logins are held logins of the Codex and grok families (Q57). A Copilot account is a
   `gho_` or `github_pat_` GitHub token, presented on `api.githubcopilot.com`
   only in place of the device's `openshell:resolve:env:` placeholder. The
   Antigravity GUI is not routed: remote mode refuses an `antigravity` launch
   (Q56).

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
  request in flight when that fits the agent's client timeout, and parked
  `Dormant` by the device's daemon until the reset when it does not
  ([Remote-LLM-Proxy-Account-Selection.md § Runtime switching and wait-out](Remote-LLM-Proxy-Account-Selection.md#runtime-switching-and-wait-out);
  ☐ the park,
  [issue](../issues/2026-11-30-rar-areq8s-park-until-reset-is-delivered-neither-in-remote-mode-nor-for-daemon-executed-tasks-while-its-sections-are-marked-implemented.org)).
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
- ☐ **Settings that change the route.** A session under a repository LLM policy starts only when its
  egress is confined to the proxy or the launch's check of the agent's settings
  is clean
  ([Remote-LLM-Proxy-Launch.md](Remote-LLM-Proxy-Launch.md#settings-that-would-take-the-session-off-the-proxy)).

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

## Vault Account Registry

☐ Approved, 2026-10-26 (commit `bd53ba150`); nothing is implemented except
adoption (Q80). The design, decisions Q67-Q79, the migration of the current
deployment and the resolved open questions are in
[Vault-Account-Registry.md](Vault-Account-Registry.md). ☐ Revision approved
2026-10-27 (approved by the operator's instruction to implement VAR-AREQ1 and VAR-AREQ2), implemented in three phases (2026-10-27; what
remains is listed in
[Vault-Account-Credentials.md § Implementation notes (phase 3)](Vault-Account-Credentials.md#implementation-notes-phase-3)
and [Operations § Implementation (phase 3)](Vault-Account-Credentials-Operations.md#implementation-phase-3)):
accounts and the credentials minted in them are separate records, so one
account can be used on several devices at once
([Vault-Account-Credentials.md](Vault-Account-Credentials.md), decisions
Q81-Q92, `VAR-AREQ2`).

### Authoritative Requirements (`VAR-AREQ1`, `VAR-AREQ2`)

Stated by the operator on 2026-10-26. They change only by the operator's
decision
([Spec-Driven-Development.md § Authoritative Requirements vs. Design](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)).

#### VAR-AREQ1: Every account the fleet uses is managed and observed in the vault

_Approved 2026-10-26 (commit `bd53ba150`)._

> **Revision 2026-10-26, approved 2026-10-27** (approved by the operator's instruction to implement VAR-AREQ1 and VAR-AREQ2). The outcome
> is unchanged. One phrase changes, because an account can now have several
> credentials, each with its own holder
> ([Vault-Account-Credentials.md](Vault-Account-Credentials.md)), so "which
> device holds its secret" no longer names one device:
>
> - Approved: "and for each one which device holds its secret, whether it is
>   active or retired"
> - Approved 2026-10-27: "and for each one its credentials and which device holds each
>   one's secret, whether it is active or retired"
>
> Nothing else in this areq changes: "single-holder login" still names each
> rotating sign-in, which is now one credential.

From any enrolled device of a vault, the operator sees every account the fleet
uses, including single-holder logins and the logins the remote LLM proxy
holds, and for each one its credentials and which device holds each one's
secret, whether it is active or retired, its plan, and its limits and their
state. From any enrolled device the operator can add, retire and remove an
account. The secret of a single-holder login stays on its holder and is never
distributed to another device; only a handover to a new holder moves it.

- _Non-negotiable constraint:_ the vault is that one place. A host-local
  registry may keep a copy of what the vault lists, but no host keeps, beyond
  its next sync with the vault, an account the vault does not list.
- _Rationale:_ today a held login is listed only in the proxy host's own
  store, and a workstation's rotating login only on that workstation, so no
  single device shows which accounts exist, who holds them and in what state,
  and managing one needs a shell on its holder.
- _Observed:_ with logins held by the proxy host, a login held by a
  workstation and a shared API key, a third enrolled device lists all of them
  with holder, state, plan and limits; a retire made there takes effect on the
  holder at its next sync and shows on every device; no vault object holds the
  token of a single-holder login, except a handover addressed to its next
  holder; and no device's registry lists an account the third device does not
  ([Vault-Account-Registry.md § Verification](Vault-Account-Registry.md#verification)).

#### VAR-AREQ2: One account can be used on several devices at once

_Stated 2026-10-26; wording approved 2026-10-27 (approved by the operator's instruction to implement VAR-AREQ1 and VAR-AREQ2)._
The operator's statement is quoted under _Rationale_; the outcome is the first
paragraph, and the means the operator named (a credential minted per device)
is recorded as a non-negotiable constraint.

An account the operator uses on several devices (workstations, the remote LLM
proxy host) can be used on all of them at the same time, without one device's
use breaking another's sign-in. The account is listed once, with its plan and
limits, and every credential minted in it is listed under it.

- _Non-negotiable constraint:_ a device whose agent or client needs a
  credential file of the account gets a credential minted for it in that
  account, so no non-reusable credential (a rotating token family) is ever
  used by two devices. Serving the account from the remote LLM proxy is one
  way to use it from several devices, not the only one.
- _Rationale:_ the operator: "we need to discriminate between accounts and
  non-reusable credentials minted in a particular account. It's possible to
  use the same account on multiple computers and our system should allow for
  this by minting multiple credential files when the third-party agent/client
  needs them." A provider counts usage per account and rotates tokens per
  sign-in.
- _Observed:_ two workstations and the proxy custodian use one account
  concurrently, each with a credential of its own; the simulated provider
  receives no refresh token from two devices and detects no reuse; every
  device lists one account with three credentials; a limit reached through
  one credential stops new work on the account on every device
  ([Vault-Account-Credentials-Migration.md § Verification](Vault-Account-Credentials-Migration.md#verification)).

It complements
[CRED-AREQ1](Credential-Automation.md#cred-areq1-fleet-wide-visibility-of-credentials-sessions-and-factors)
(fleet-wide visibility in the WebUI and TUI) and keeps
[CRED-AREQ6](Credential-Automation.md#cred-areq6-multi-executor-lineage-and-device-binding-safety)
(one holder per rotating lineage).

#### VAR-AREQ3: An account's pool of credentials decides which accounts are admissible

_Stated 2026-11-15 by the operator; amended 2026-11-16 at the operator's direction. Status: ✓ Approved 2026-11-16 by Zahary Karadjov, on the terms of the decisions Q120-Q126 ([Vault-Account-Credentials.md](Vault-Account-Credentials.md#pooled-credentials-admission-and-central-assignment-var-areq3)). Partly implemented (2026-11-19): membership, the reserve-to-consume claim with its single owner, and the admission hook (milestones M27.1 to M27.4); HA failover (M27.5) is not started._

An account can hold several non-reusable credentials at once, each a rotation
family of its own, on its own holder. Today an account whose tried credential
is exhausted or limited is not admissible for new work, even when another of
its credentials could serve. The pool makes that account admissible again when
a currently unused, usable member exists. It changes which accounts reach the
existing selection order; it does not change how that order dispatches
([Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)).

- _Non-negotiable constraint:_ interchangeable tokens, but rotation families are
  not shared. A member's refresh token never becomes another member's copy, and
  no two members share a family. A token moves only by a handover (VAR-AREQ1,
  Q92), and a member is added only by a sign-in (Q85), as
  [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md) states.
- _Non-negotiable constraint:_ a credential keeps exactly one holder at a time
  (CRED-AREQ6, Q84).
- _Non-negotiable constraint:_ limits stay per account (Q86).
- _Non-negotiable constraint:_ central assignment. A single authority assigns
  pool members, through the reserve-to-consume claim path of
  [MAS-INV24](#mas-reset-invariants) and gap G1, so one credential is never
  assigned to two computers that use it at the same time. A device never assigns
  a member on its own. Members are interchangeable and selection is account-level
  only: which usable member a host gets does not matter, so no member ordering is
  configured.
- _Non-negotiable constraint:_ no transparent fallback to a reusable credential.
  A reusable credential (an API key or a setup token) is used only when a
  capability or scope it uniquely provides is explicitly requested. With an empty
  rotatable pool and no such scope, the account defers or is unavailable until a
  new member is minted.
- _Non-negotiable constraint:_ in a redundant hub or proxy configuration, the
  central account state is synchronized through the persistent HA database, in
  the team-sharded active-active lease layer of
  [Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md), so a
  failover of the owning replica keeps every assignment.
- _Rationale:_ today a device that finds its tried credential exhausted cannot
  use another of the account's credentials, so admissible capacity is lost even
  when it exists. Admission is the one place where that capacity is counted, so
  the pool belongs there.
- _Observed (target):_ an account whose tried credential is exhausted becomes
  admissible while an unused member exists on another holder. Two computers that
  request at once receive different members, or one waits; neither receives the
  same member. In an HA configuration, failover of the owning replica keeps the
  assignment.

It refines VAR-AREQ2, which named one credential in use at a time, and keeps
CRED-AREQ6. The decisions Q120-Q124 and the open questions are in
[Vault-Account-Credentials.md § Pooled credentials, admission and central assignment (VAR-AREQ3)](Vault-Account-Credentials.md#pooled-credentials-admission-and-central-assignment-var-areq3).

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
   ([Local-State-Classes.md § Unavailable stores](Local-State-Classes.md#unavailable-stores),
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

- `AccountStatus != Active`, or an account standing other than `active` (`MAS-AREQ8`)
- for a local launch, an account its organization refuses for the agent's subscription login
  ([§ Accounts their organization refuses](#accounts-their-organization-refuses))
- `concurrent_sessions >= max_concurrent_per_account` (default 2)

Two conditions keep an account out of the scored ranking only. The most-recently-used fallback
below may still choose it, as the last resort:

- inside the health-probe back-off window (`telemetry.next_verify_after > now`)
- past `telemetry.expires_at`

_Design choice, 2026-12-27._

Soft scoring components combine additively:

- **`weekly_pressure`** — `clamp(log2(remaining_quota_fraction / remaining_time_fraction), -2, 5) *
W_PRESSURE`. The pressure ratio asymptotes high as a window nears reset with quota still on the
  table, capturing the depletion goal.
- **`new_window_bonus`** — linear decay from `W_FRESH` at the moment of window reset to zero
  after `fresh_window_seconds` (default one hour). Captures the fresh-window-grab goal.
- **`five_hour_risk`** — quadratic in inverse headroom times the current concurrent load.
  Penalizes low-headroom accounts under load. Drives the rolling-cap-risk goal.
- **`failure_backoff`** — quadratic in `consecutive_failures` from the health probe. Soft
  back-off outside the back-off window.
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

When the scored selection places nothing, `Auto` falls back to the most-recently-used account
among those it may still bind: below its concurrency bound and not refused by admission
([§ Five-hour admission](#mas-admission), "Every binding path"), so an account in back-off or past
`telemetry.expires_at` can be chosen and an account at its bound never is. The choice is surfaced
via `SelectionReason::PolicyFallbackMostRecentlyUsed` so operators can distinguish "policy was
happy" from "policy gave up and we picked the least-bad option". With no such account the launch
ends as "When no account passes" in [§ Five-hour admission](#mas-admission) says.

The single-account fast path (`SelectionReason::OnlyAccount`) short-circuits above the strategy
dispatch and is unaffected by `Auto`.

<a id="accounts-known-to-be-at-a-limit"></a>

#### ✓ Accounts known to be at a limit (FC10, decision Q98)

An account is **known to be at a limit** when one of its plan windows (any kind and scope except
`overage`) was reported at its limit (`limited`; for a reading in `RateLimitInfo` form, nothing
remaining or 100 % used) and that window's reset is still ahead. This is the `held` state of
[Account-Limits-Dashboard.md § Staleness and presumed resets](Account-Limits-Dashboard.md): a held
limit does not age, so the freshness budget of decision Q86 (15 minutes, or twice the scheduler's
interval) never discards it, and a limit whose reset has passed holds nothing (the window rolled
over). An account nobody has observed ("no data yet" in `ah credentials status`) is **not** known
to be at a limit: it is usable. The rules, for every local launch path (`ah agent start`, the
direct launchers, the host-home launch `ah <agent> --home-isolation host`) and the remote proxy host:

1. **A launch never starts on an account known to be at a limit while another usable account
   covers the agent.** Such an account is removed from the candidates before the single-account
   shortcut and before every strategy (`default`, `round-robin`, `highest-limit`, `balanced` or its alias `auto`), after the
   repository policy filter (`credential_selection::select_credential_with_load`). The scored
   policy applies the same rule inside `select_assignments` (`ah_credentials::selection`), so
   `ah review`, session forks, the resume fallback and the remote proxy's ranking follow it too.
   When **every** permitted account is at a limit, the launch is not refused: the account whose
   limit lifts first is chosen (`SelectionReason::AllAtLimit`), and the launch says so (rule 5).
2. **A pin is a preference, not an override.** A configured default
   (`[credentials] default-accounts`), a task's account hint, and a continuation's session affinity
   (its persisted `associated_account`, re-bound by
   `session_affinity::rebind_continuation`, which then falls back inside the persisted policy and
   records `SessionAccountSwitched(resume_account_unavailable)`) are skipped while their account
   is known to be at a limit and another account is free. On the remote proxy host the affinity
   record and the device's hint (steps 2 and 3 of
   [Remote-LLM-Proxy-Account-Selection.md § Which account a session gets](Remote-LLM-Proxy-Account-Selection.md#which-account-a-session-gets))
   follow the same rule. Like every implicit choice, none of them binds a new session to an account
   at its concurrency bound or one the admission stage refused ([§ Five-hour admission](#mas-admission),
   "Every binding path"): the launch then continues to the next step (a continuation to its fallback,
   chosen through the admission stage). A continuation of a session still `Live` on its account binds
   no new session and keeps it at any load (`MAS-INV5`).
3. **Only `--account` overrides.** An account the user names for this launch is used even when it
   is known to be at a limit (the remote proxy's named account likewise, step 1), with a `warn`
   saying until when.
4. **The local proxy's alternates** (`--llm-api-proxy-url` sessions, the automated switcher of
   `RAR5`) are ordered with every free account before those at a limit, so the switcher, which
   takes alternates in order, tries free accounts first.
5. **A launch says which account it chose and why, at once** (issue
   `2026-11-04-a-launch-with-every-account-at-its-limit-hangs-blank-and-never-says-why`). Every
   implicit choice among stored accounts (no `--account`, no prompt), and every continuation that
   re-binds its persisted account (or a permitted fallback), prints on stderr, before the agent
   starts (a recorded launch's terminal shows it), an **account notice**, one line per entry,
   each prefixed `ah: <agent> accounts:`. Its first line names the account it starts on and that
   account's state; on an account known to be at a limit it says that every usable account is at
   a usage limit, and in how long and when the chosen one's limit lifts. Then one line per usable
   account considered, with its state: `room` (a reading within the freshness budget of decision
   Q86, 15 minutes), `full` (known to be at a limit), `stale, unknown` (an older reading) or
   `unknown: no data`, each with its windows' shares (`weekly 2%`, `5h 1%`), resets and the age of
   the reading (`read 2h39m ago`). Then one line per registry account of the agent the launch
   could not use, with why (`signed out: refresh token expired on <date>`, `no credential is
stored on this host`, `its credential is on other devices only`, `it is encrypted, and a launch
has no passphrase`, its status, the repository LLM policy) and that account's windows when
   known. A launch with no usable stored account says so and that the agent keeps its own login.
   A **routine** choice — one usable account, not at a limit, no account passed over and no
   refresh made — has nothing to explain: it prints its first line only (`ah: claude accounts:
starting on '<name>' (<state>).`), so the ordinary single-account launch still names the account
   it runs on in one line. A remote-mode launch, whose account the proxy host chooses, prints that
   one line too, naming the account the host bound (`ah: claude accounts: the remote LLM proxy
started the session on '<name>'.`), as soon as the capture session is open. Without that line a
   pane showed an agent's refusal with no way to tell which account had been chosen, so the
   account could be neither named nor excluded. Every notice, routine or not, is appended to the session's durable event log as a
   log event whose message begins `account_selection:` (`account_selection:
every_account_at_limit:` and level `warn` when the launch starts on an account at its limit,
   level `info` otherwise), which `ah session show`, the hub and the monitor read. A launch never
   waits for a limit to lift: an interactive agent shows the limit itself, and a one-shot launch
   moves ([§ A limit met at start](#a-limit-met-at-start)). Whether an interactive launch with
   every usable account full should wait with a countdown or refuse instead is an open product
   decision; until it is made, it starts. An explicit `--account` prints no notice: the person
   chose. Implementation: `account_resolution::AccountNotice`,
   `account_resolution::notice_for_rebound`, `LaunchAccountAffinity::record_account_notice`.
6. **A signed-out account is not usable; a stale one is unknown, not full.** An account whose
   stored login is signed out — its refresh token, or its issued token, past its expiry; an
   expired access token with no refresh token; or a last verification that found the login
   expired — is never chosen implicitly, never re-bound by a continuation, and does not count as
   free when a continuation decides whether to leave an account at its limit; the notice names
   it. The same holds for every account this host cannot launch (no credential stored here, held
   by the remote proxy, encrypted). A stale reading (or none) makes an account unknown: it stays
   usable and ranks ahead of every account known to be at a limit (rule 1); it is never taken
   for full.
7. **Stale readings are refreshed first.** Before a launch without `--account` chooses among two
   or more accounts this host can launch (and before a continuation re-binds), the readings of
   those accounts that are missing or older than the freshness budget of decision Q86 (15
   minutes) are refreshed through the running local daemon's manual refresh (the path
   `ah credentials status --refresh` takes), within 6 s in total, connecting to the daemon
   included; the launch then chooses on the reloaded store, and the first line of its notice says
   how many of those readings came back (`refreshed 1 of 3 stale or missing readings before
choosing (within 6s); the others count as unknown, not full`). An account known to be at a
   limit is not refreshed (a held limit does not age), nor is one the host cannot launch (a
   signed-out login's reading never comes back). With a single launchable account there is no
   choice and nothing is refreshed. No daemon is started for it, and a refresh that fails or runs
   out of time is not a launch failure: the launch chooses on the readings it has, and the notice
   of rule 5 shows their age. Implementation: `account_resolution::stale_for_selection`,
   `credentials::status::refresh_before_selection`,
   `AgentStartArgs::refresh_stale_readings_before_selection`. Remote-mode launches choose on the
   proxy host and are not refreshed here, nor are host-home launches that keep the agent's own
   login.

<a id="accounts-their-organization-refuses"></a>

#### Accounts their organization refuses

An organization can turn off Claude Code's subscription access for its accounts. The provider then
answers every request on such an account's login with the **organization refusal**: a `401` or a
`403` whose message says "OAuth authentication is currently not allowed for this organization".
Claude Code shows it as "Your organization has disabled Claude subscription access for Claude
Code" and stops. Nothing the agent or the fleet does gets past it, and it is not a limit: it has no
reset. The remote proxy host has handled it since RLP-AREQ7
([Remote-LLM-Proxy-Account-Selection.md § The organization refusal](Remote-LLM-Proxy-Account-Selection.md#the-organization-refusal)).
A local launch did not: its automatic selection kept starting new sessions on the refused account,
and nothing on the device recorded the refusal. These rules cover every local launch path that
FC10 covers.

1. **The capture proxy recognises the refusal.** The transparent capture proxy of a local launch
   (`llm-api-proxy`'s MITM) knows which stored account the agent presents: `--credential-account`
   names it. An answer is the organization refusal when it is a `401` or `403` whose decoded body
   holds the refusal's message (`ah_credentials::account_health::is_organization_refusal`) and it
   came from that account's own provider: it answers one of the agent's inference requests (as the
   proxy classifies them) on a host the launch routes to the provider, never a forward-only host.
   The proxy intercepts only the hosts its routes name, so no third party's answer reaches it; the
   same message answering a bootstrap or telemetry call is ignored. The refusal is attributed to the launch's stored account, keyed
   `<agent>:<name>`. An active `--account-credential` profile whose id names no stored account is
   not recorded (a warning says so): no stored account would be excluded by it. The answer still
   reaches the agent, because a capture session has no account to switch to.
   - **On the host it is recorded at once.** A launch whose capture proxy runs on the host and
     that runs on a stored account hands the proxy `--account-health-dir` (the device's
     credential store, resolved while the launch's environment still names it, before it scrubs
     `AH_HOME`), `--account-health-agent` and `--credential-account`, whether or not the launch
     also records limits: with no daemon database, no device id or a daemon that refused the
     limit-ingest capability the refusal is recorded all the same. The proxy records it in
     `launch-account-health.json`, in the health file format `ah-account-health/v1`, as the remote
     proxy's record does: state `unhealthy`, cause `organization_refused`, class
     `oauth_org_not_allowed`. Every capture proxy and launch on the device reads and rewrites that
     file under its lock (`.launch-account-health.json.lock`), so concurrent sessions never lose a
     record. It is a separate file from the remote proxy's `account-health.json`, which that proxy
     rewrites whole from memory. A store that cannot be written is logged and does not fail the
     request.
   - **From a sandbox it is handed over through a marker.** A sandboxed capture proxy cannot
     reach the credential store. Before it starts, the launcher writes a **launch record** for the
     session in the store, which the sandbox never sees: `launch-capture-accounts/<hash>.json`,
     named by a hash of the capture directory, holds that directory and the account id. It hands the proxy
     `--organization-refusal-marker` with `--account-health-agent` and `--credential-account`.
     On the refusal the proxy writes `organization-refusal.json` into its own capture directory:
     format `ah-organization-refusal/v1`, the account id, the time and the provider host, and
     nothing else (no body, no message, no credential). Every local launch's selection first
     imports markers, walking the store's own launch records (never the capture root, so a marker
     another store's launch made is never touched): for each record it reads the marker in the
     record's capture directory, if any. The marker is read through the file it opens, never by
     path: the capture directory is opened without following a symbolic link in any component of
     its path (each component through the one before it, from `/`; the launch record holds the
     directory as it resolved when the launcher wrote it, so a link a sandboxed agent puts in
     place of a parent is refused), the marker is opened through it without following one and
     without blocking (a FIFO in its place never holds the import), checked to be a regular file on the opened descriptor, read up to 1 KiB
     and one byte, and removed through the directory's handle. A marker is parsed strictly and
     honoured only when it names the account id its launch record names; it is then recorded as
     above and removed, the whole import under the file's lock, so each marker is consumed once. A
     marker that is a symbolic link, not a regular file, oversized, malformed or names another
     account is removed with a warning and records nothing. A launch record whose capture directory no longer exists (it expired) is removed.
   - **Accepted residual.** An agent inside the sandbox can write its own capture directory, so it
     can forge a marker. Since a marker counts only for the account its session was launched with,
     a forged one can at worst exclude that session's own account until it is verified again
     (rule 4); it can never exclude another account or touch a credential. A daemon ingest route
     for refusals, which the agent could not forge, is a follow-up.
   - **Known residual of the provider check.** What makes an answer the account's provider's is
     the proxy's classification of the request as one of the agent's inference requests on a host
     its routes intercept. A launch whose route sends inference to a custom backend or a gateway
     therefore records a refusal that backend answers with the provider's message. The sandboxed
     path is covered by unit tests of the marker, the launch record and the proxy's writing, not
     by an end-to-end sandboxed launch.
2. **Selection excludes a refused account.** A local launch treats an account that has a refusal
   record in either file of its store (`launch-account-health.json`, or the remote proxy's
   `account-health.json` when this host serves it) as not usable. This covers the implicit choice
   among stored accounts, a continuation's re-bind and its fallback, a task's account hint and a
   configured default. Unlike an account at a limit, a refused account is never the
   every-account-at-limit fallback. A refusal file that cannot be read or does not parse, or a
   store that cannot be resolved, counts as no refusals, and the launch logs a warning naming the
   file (never its content), so a lost record is visible rather than silent. The account notice of FC10 rule 5 names it with
   `not usable here: its organization refuses the agent's subscription login (since <time>)`.
3. **A pinned launch stops instead of failing over.** A launch pinned to an account with
   `--account` (what `ai --ah-account` passes) is the person's choice, so it never moves to
   another account. When that account has a refusal in force, the launch does not start the
   agent: it exits non-zero with `ah: <agent> accounts: '<name>' is pinned with --account, and its
organization refuses the agent's subscription login (since <time>); pin another account, or
run 'ah credentials verify <name>' once the organization allows it again.`. A wrapper that relaunches on
   failure (`ai-launch-retry`) must not retry it as it is. A resumed session that is not pinned
   re-binds its stored account only while that account is usable (rule 2 covers the re-bind),
   so a restore never re-pins a refused account; a resume that passes `--account` is pinned.
4. **The exclusion ends when the account is verified again.** The record holds until a successful
   verification is recorded for the account after the latest refusal (`ah credentials verify`, a
   re-authentication or a new login). Selection reads that verification from the registry, as the
   remote proxy does (decision Q95). A successful answer to another endpoint never ends it.
5. **Weekly limits stay FC10's.** An account known to be at its weekly limit is already skipped by
   FC10 rule 1, and a limit met at start moves a one-shot launch. Accounts their organization
   refuses do not change that.

Implementation: `ah_credentials::account_health::{record_launch_organization_refusal,
organization_refusals, import_organization_refusal_markers}`,
`account_resolution::launch_usable_accounts`, the MITM's `--account-health-dir`,
`--account-health-agent` and `--organization-refusal-marker`, and the launcher's
`agent_launchers::with_account_health_args`.

The window component is consistent with this: a spent weekly quota is the floor of
`weekly_pressure` (`log2` of zero clamped to −2), never the neutral 0 of "no telemetry".

_Before FC10:_ none of this held. The scored policy treated a spent weekly window exactly like an
unobserved one (`weekly_pressure` returned 0 for zero remaining quota) and broke the tie with the
rotation hint, which `auto` never advances, so the first candidate in most-recently-used order won
every time; the other strategies, the configured default, task hints and affinity read no limit
at all. The account that reached its limit, being the one in use, was the most recently used, and
a launch started on it again and again (a host-home `ah claude -- -p hi` on a weekly-limited account
while 19 other accounts had no data).

<a id="a-limit-met-at-start"></a>

#### ✓ A limit met at start moves the launch (FC10, decision Q98)

A **one-shot** local launch (`-p`, `exec`, `--non-interactive`;
`ah_agents::one_shot::is_one_shot_launch`) on an account the launch **chose** (no `--account`)
whose agent exits non-zero after meeting a usage limit on its first request is made again, and
the next selection skips the account (rule 1 above). Detection uses the transparent capture
wrapper's limit recorder
([Account-Limits-Dashboard.md § Rank 1](Account-Limits-Dashboard.md), sink (a), which waits for its
writes before it exits): after the agent exits, the launcher reads the daemon database and moves
when the account has a plan window at its limit with the reset ahead, observed during this
launch, and the first observation of that window during this launch was already the limit (no
request on the account succeeded first). For Claude Code that is the `429` whose
`anthropic-ratelimit-unified-7d-status` (or `-5h-`) is `rejected`. "First" has to be provable, so
the launch is not moved when another window of the account was observed earlier in the launch,
when the window had a reading under its limit within the store's 10-minute deduplication period
before the refusal (an answered request repeating that reading leaves no history row of its own),
or when the account's `overage` window was seen open in the launch (extra usage answered the
requests, Claude Code's `isUsingOverage`).

The launch is made again from its own argv, with exactly the environment it started with (nothing
the first attempt set on the launcher's own environment reaches it) and its assembled prompt
handed over, as a re-run in a branch view is; a line on stderr names the account,
the window and its reset. A continuation with the same session id re-binds through rule 2, so the
switch is on the session row. The moves end with the registry (each needs an account newly known
to be at a limit) and are capped at 10. Implementation: `crates/ah-cli/src/agent/limit_rollover.rs`
and `AgentStartArgs::run_prepared_command_and_exit`.

Why the launch and not the proxy: on the capture path the agent sends its own login and the
wrapper never substitutes another account's credential; moving a running agent to another login
is the credential-switching shim's job, whose local mode is deferred
([3rd-Party-Agents/Credential-Switching.md](3rd-Party-Agents/Credential-Switching.md); M1′, approved
in its Q1 on 2026-10-28, runs in remote mode only). A limit met before the agent produced
anything loses nothing when the launch is made again. Sessions through the local LLM API proxy (`--llm-api-proxy-url`) keep the proxy's own
`RAR5` switching, and remote mode the proxy host's roll-over (Q94).

Not moved: an account named with `--account`; an interactive launch (the agent shows the limit to
the person at it and keeps running); a limit met after the agent was answered, or one that cannot
be shown to have come first; a launch whose agent shares a stdin that is a pipe, a socket or a
file (the first agent may have read it, and a re-made launch could not give it again; under the
session recorder the agent's stdin is the recorder's terminal); a launch whose
capture wrapper records no limits (no daemon database, no device id, or a devcontainer or VM); a
launch that registered its own session row (`adopted_session_row`). The refused attempt's own
output (Claude Code's "You've hit your weekly limit") has already reached stdout when the move
starts.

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

_Decided update (operator, 2026-11-14, OD-28 to OD-35):_ for Codex the source clone shows list and consume calls, so the trigger exists in principle. [Banked reset credits](#mas-reset-credits) splits this section's `available_resets` into a read-only supply fact and a gated claim action, and records that a claim also changes the weekly schedule. The text above stays as the shipped design until the banked-reset policy is implemented.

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

<a id="model-access-and-reserve-planning"></a>

### Model Access and Reserve Planning (requirements approved 2026-11-14, design 🚧 proposed)

_Status:_ 🚧 Design, except [Five-hour admission](#mas-admission) and
[Weekly-window admission](#mas-weekly-admission), which are implemented in one gate library at the
sites that Five-hour admission's status names. Nothing else here changes the shipped `SelectionStrategy::Auto` until the
operator approves it. It extends the capacity planner of
[Weekly-Limit Resets and Capacity Planning](#weekly-limit-resets-and-capacity-planning-provider-gated),
which names "demand-aware, reserve-holding" planners as plug-ins, and reads the account limits
store ([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md)). Every account, model and
number in this section is an invented fixture (`orion-max` is not a real model).

_Approval (operator, 2026-11-14)._ The requirements `MAS-AREQ1`..`MAS-AREQ6` are approved
(`[status:approved]`). The operator added `MAS-AREQ7` (accounts whose weekly limit resets sooner are
used first) the same day, with a strong, near-ordering preference; its wording is
`[status:proposed]` until the operator confirms it. The decisions `OD-1`..`OD-35` were decided by the operator the same day ([Operator decisions](#mas-operator-decisions)). The design invariants, the mechanisms and the experiments below remain hypotheses that change nothing in the shipped `SelectionStrategy::Auto` until they are implemented and validated.

_How this section is organized._ Two kinds of statement live here and they are kept apart
([Spec-Driven-Development.md](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)):

1. **Authoritative requirements** (`MAS-AREQ1`..`MAS-AREQ5`, `MAS-AREQ6`, added later, and
   `MAS-AREQ7`, added 2026-11-14), the outcomes the operator gets, each with a measure, and the
   **constraints** and **priority order** that bind every design. No mechanism appears in them.
   `MAS-AREQ1`..`MAS-AREQ6` are `[status:approved]` (the operator, 2026-11-14); `MAS-AREQ7` is
   `[status:proposed]`. Only the developer confirms or changes them.
2. **Proposed design**: the **design invariants** (structural rules that must hold in any
   implementation and that tests check directly), and the **mechanisms** (models, formulas,
   numbers), which are **hypotheses**. Each mechanism has a record in the
   [Design element register](#mas-register) that names the requirement it serves, why it should
   work, the tests and experiments that validate it, the acceptance threshold and the fallback if
   it fails. A better mechanism that serves the same requirements at least as well replaces it.

The test strategy is its own document, [Account-Selection-Test-Strategy.md](Account-Selection-Test-Strategy.md).

#### Problem

Some models are reachable only through some accounts: a plan tier, a provider, or a per-model
quota decides it. When the last account that reaches a scarce model is depleted, the model is cut
off until a limit window resets, even though other accounts of the same agent are idle. The
depletion goal ("leave no quota on the table") pushes the selector toward exactly that outcome:
the account closest to its reset is the one it drains hardest. Two further costs sit beside it.
Driving too many sessions through one account hits its 5-hour limit, and a provider that meters
that window stalls **every** session then running on the account; a stall longer than the prompt-cache
lifetime makes each of them re-read its whole context into a cold cache (research 2026-10-25: the
documents support this mechanism, not an invalidation by the limit itself, which stays a
hypothesis for probe P8 to measure, [S3](#mas-research)), so the
cost of one over-admission is paid by sessions that did nothing wrong. And an operator who holds
many accounts wants them drained quickly, because providers occasionally reset every account at
once and quota drained before such a reset is worth more than quota still on the table after it.
The selector therefore needs inputs it lacks today: which accounts reach which model, how much of
each model the fleet will want before the window that restores access, and how fast a session
about to start will spend the account's 5-hour window.

<a id="mas-areqs"></a>
<a id="mas-areq1"></a>

#### Authoritative Requirements (`MAS-AREQ1`..`MAS-AREQ5`) `[status:approved]`

_Approved by the operator on 2026-11-14 (`MAS-AREQ1`..`MAS-AREQ5`; `MAS-AREQ6` below, with the
same approval; `MAS-AREQ7` below is added and still proposed)._

`MAS` is "Multi-Account Selection"; a grep of `specs/`, `milestones/` and `docs/` found no
existing `MAS-` identifier before `MAS-AREQ1`, and none of `MAS-AREQ2`..`MAS-AREQ5`,
`MAS-CON1`..`MAS-CON5` or `MAS-INV1`..`MAS-INV15` (the last two series are defined below). IDs are
never reused. Each requirement is an outcome with a measure; none names a model, a formula or a
parameter, so any design that meets the measures satisfies it. The measures are checked by the
simulations and backtests of the [test strategy](Account-Selection-Test-Strategy.md) and, once
traces exist, on recorded metadata.

- **`MAS-AREQ1` — Model access is kept through the model's limit window**:
  - _Outcome_: The fleet keeps access to each model it needs throughout that model's limit window,
    against the demand the fleet can expect for it. For demand that cannot move to another model, at
    least one account can serve the model at every instant until the window that restores access.
    When the fleet cannot achieve this, the operator is told so, with the shortfall, instead of
    being led to believe it.
  - _Measure_: for each scarce model and limit window, the probability that no instant lacks a
    serving account while such demand exists is at least $q$ (default 0.9; the operator may set
    it), measured over simulated and backtested windows to within 0.02; every window in which the
    fleet cannot reach $q$ is reported as infeasible with the unfunded amount.
  - _Rationale_: A model reachable through a single account is lost for the rest of a window by one
    over-eager draw-down, whereas protecting exactly the forecast need costs little.
  - _Observation_: `ah credentials status` and the WebUI report, per scarce model, whether access
    is protected or infeasible; the model-outage count is a metric.

<a id="mas-areq2"></a>

- **`MAS-AREQ2` — Launching sessions does not make an account hit its 5-hour limit**:
  - _Outcome_: Starting sessions on an account does not exhaust that account's 5-hour usage window.
    Hitting it has a high cost, which the operator holds: it stalls every concurrent session on the
    account, so the harm falls on sessions that did nothing wrong. _Revised 2026-10-25: the earlier
    text said a limit hit invalidates the provider's prompt caches. The mechanism by which a hit
    costs provider cache is not established (the documents support a cold re-read after a stall
    longer than the cache lifetime, not an invalidation by the limit itself,
    [S3](#mas-research)), so it is a hypothesis to be measured by the experiment of probe P8, not
    a fact; the outcome and the measure below are unchanged._ The operator sets
    how much headroom to keep in the window (default 15%). The outcome holds whether the operator
    or an automated run launches the session, and holds more weakly, but measurably, when Agent
    Harbor's expectation of how fast sessions spend is wrong. _Operator ruling 2026-11-15, via the
    campaign manager:_ a window that reports only a used percentage (a subscription window) is
    gated with capacity $\hat C_5 = 100$: one percentage point is one unit, and the burns, spends,
    rung-4 default and background drain on such a window are in points; it does not wait for a
    calibration of $\hat C_5$.
  - _Measure_: the share of (account, 5-hour window) pairs, among those with at least one launch
    that Agent Harbor placed by its own choice, in which the account reached its 5-hour limit
    because of that load, is at most $\beta$ (default 2%) when its expectations are right. When the
    real spending rate is 3 times or 10 times the expectation, the share on the reference steady
    workload is at most $5\beta$ and $10\beta$ (the other workloads have their ceilings in the test
    strategy), is never worse than placing sessions by a concurrency cap alone, and does not
    decrease as the error grows. Launches the operator forced (a named
    account, or an explicit override after a warning) and spending outside Agent Harbor are
    counted and reported apart. _Proposed amendment to the measure (`[status:proposed]`, until the
    operator confirms it):_ the pairs counted are those in which at least one session that Agent
    Harbor placed by its own choice ran, whether it was launched in that window or carried into it
    from the window before, so a window that only carried sessions placed earlier, with no new
    launch, is measured too.
  - _Rationale_: One over-admission stalls every concurrent session on the account (and, if the
    cache hypothesis above holds, their caches), so it is worth more than any scoring preference.
  - _Observation_: a metric of 5-hour limit events per account window, split by cause (placed by
    Agent Harbor, forced, outside), and an audit event per forced launch.

<a id="mas-areq3"></a>

- **`MAS-AREQ3` — Subscription capacity is not wasted**:
  - _Outcome_: Accounts are drawn down as fast as `MAS-AREQ1` and `MAS-AREQ2` allow, so quota
    unused when a window ends or the provider resets is minimized. The operator can state how
    fast to deplete (today a typical operator depletes accounts in 2 to 4 days of a 7-day window),
    and the fleet tells the operator, per account, when that target is unattainable and when it
    will be attained instead.
  - _Measure_: with enough work available, the share of an account's window quota unspent at the
    window's end exceeds the best achievable (the offline optimum that keeps the same 5-hour
    headroom and the model access of `MAS-AREQ1`) by at most 3 percentage points; an account past its target depletion time is
    drawn down within 1.5 times the best achievable time; and an unattainable target is reported
    with the earliest attainable time, never silently chased.
  - _Rationale_: Money paid for quota that expires is lost, and a fast drain maximizes the value of
    a provider-wide reset.
  - _Observation_: the wasted-quota fraction per window and time-to-deplete per account, with the
    reported attainable depletion time.

<a id="mas-areq4"></a>

- **`MAS-AREQ4` — No launch is stranded by selection**:
  - _Outcome_: Every launch request gets an account, or a bounded wait whose cause is explained,
    and the operator can always start an interactive session. A launch request is any start of a
    third-party agent process, in every mode: a launcher, the ACP client, an ACP server's adapter
    and a REST or daemon task (approved 2026-11-12 by Zahary Karadjov;
    [ACP.md § Credentials](ACP.md#credentials)). A named account, a session's
    account affinity and the repository LLM policy (RAR-AREQ1..RAR-AREQ8) are never overridden by
    any of the above, and an automated launch is never silently dropped.
  - _Measure_: zero launches without an answer; waiting time never exceeds the operator-set bound
    (default 30 minutes for the first answer and one provider 5-hour window beyond it in total);
    zero interactive refusals (an interactive gate at which the operator chooses to wait or exit is the operator's choice and not a refusal, operator 2026-11-14); zero policy, named-account or affinity violations, over every
    simulated and replayed trace.
  - _Rationale_: A selection layer that can leave the operator unable to work is worse than none.
  - _Observation_: each decision carries its reason; a wait carries its cause and expected end.

<a id="mas-areq5"></a>

- **`MAS-AREQ5` — The operator learns when the fleet is mis-balanced** (staged):
  - _Outcome_: The operator is told when there are too many or too few accounts for efficient
    development given the CPU and RAM capacity and the backlog of work, and which lever (more
    work, more or less CPU/RAM, more or fewer accounts) would help, with what it would cost to
    pull. Stage 1 delivers the diagnosis, stage 2 the recommendation.
  - _Measure_: on synthetic fleets with a known cause, the diagnosis names the cause within one
    evaluation day with precision and recall of at least 0.9; it makes no recommendation when its
    data are insufficient.
  - _Rationale_: Accounts and hosts are the two things the operator pays for; the fleet should say
    which one is short.
  - _Observation_: the capacity-balance report in `ah credentials status` and the WebUI.

<a id="mas-areq6"></a>

#### Added requirement: entitlement gating (`MAS-AREQ6`) `[status:approved]`

`MAS-AREQ6` was added by the operator after `MAS-AREQ1`..`MAS-AREQ5` and changes none of them: it
was reported separately and approved by the operator on 2026-11-14 with `MAS-AREQ1`..`MAS-AREQ5`, and
each of the five keeps its text and measure. A
grep of `specs/`, `milestones/` and `docs/` found no earlier `MAS-AREQ6`, `MAS-INV16`..`MAS-INV21`
or `E21`..`E24` of this family. The requirement is an outcome with a measure; the mechanism that
meets it is [Entitlement gating](#mas-entitlement), which is design and replaceable.

- **`MAS-AREQ6` — An account that is not entitled is never selected, and the operator can see
  why**:
  - _Outcome_: An account whose **current** plan or entitlement does not grant access to the agent,
    or to the model the session needs, is never selected for that need, at the local launcher and
    at the proxy host that selects for a device (gap G1 of
    [Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)), for every
    provider. A downgrade or an upgrade is detected and selection adapts with no manual directive:
    nobody has to write "never select this account" for a reason the account's own plan already
    states. When the entitlement cannot be read, is stale, or names a plan the fleet does not
    know, selection errs toward not selecting the account for a need that requires a known
    entitlement, and it never strands an interactive launch: the operator is told why, offered
    the choice, and nothing is picked silently. The operator can see, in `ah credentials status`
    and in the WebUI, which accounts are excluded and why (the plan label, the need it fails, the
    age of the reading). Entitlement is the prerequisite of model access: an account without it
    does not reach the model, so it is not supply in the model-access map or the reserve plan of
    `MAS-AREQ1` for that need, and an upgrade or downgrade changes that supply with no manual step.
  - _Measure_: over simulated and replayed traces, (1) the number of Agent Harbor-placed
    selections of an account whose entitlement, as the signal reports it, did not grant the need
    for longer than the detection bound $D$ (default 6 hours, the operator may set it) is zero;
    selections inside $D$ after a plan change are counted and reported apart as
    `entitlement_lag`; (2) an upgrade or downgrade that a signal reflects changes the account's
    eligibility within $D$ of the signal reflecting it, and at once on a token refresh or on a
    provider answer that denies the agent or model for the plan; (3) every exclusion carries one
    reason of the [vocabulary](#mas-entitlement-reasons) in `ah credentials status` and the WebUI,
    and the local and proxy sites give the same reason kind on the same fixture (`MAS-CON1`); (4)
    zero automated launches on an account whose entitlement is unknown for a need that requires
    a known one, and zero interactive launches that are silent about it; (5) zero interactive
    launches without an answer (`MAS-AREQ4`); (6) no raw token, claim object or cookie in any
    log, row, audit event or answer: only the plan label.
  - _Rationale_: A selector that sends work to an account the plan cannot serve wastes the launch,
    the wait and the operator's attention, and a fleet that depends on hand-written exceptions for
    each downgrade drifts from the truth the moment a plan changes. The motivating case, an
    invented fixture: four ChatGPT logins for Codex are onboarded to a proxy host's custody store,
    `codex-lab-3` holds the plan label `free`, and as an interim step a fleet controller was told
    by hand never to select it. The plan label was in the login all along, so selection should
    work this out itself, and the hand-written directive stops being needed (and is retired
    here; an operator preference such as `disabled` or `exclude-models` stays available for
    reasons that are not a plan).
  - _Observation_: `ah credentials status` and the WebUI list, per account, the entitlement state,
    the plan label, the age of the reading and, for an exclusion, its reason; per need, the
    candidates excluded; metrics for exclusions by reason, `entitlement_lag` events, stale and
    unknown states and plan changes detected; an audit event per exclusion-set change, per
    escalation offered and per operator override.

<a id="mas-areq7"></a>

#### Added requirement: accounts whose weekly limit resets sooner are used first (`MAS-AREQ7`) `[status:proposed]`

`MAS-AREQ7` was added by the operator on 2026-11-14, after approving `MAS-AREQ1`..`MAS-AREQ6`, and
changes none of them. The operator's words: accounts that expire soon should end up being selected
almost always, up to the risk of exceeding their 5-hour limit, and the policy needs an additional
weighting that gives preference to accounts whose weekly limit expires sooner. The operator chose a
strong, near-ordering preference over a soft score weight. The requirement is an outcome with a
measure; the mechanism that meets it is [Expiry-weighted ordering](#mas-expiry), which is design and
replaceable.

- **`MAS-AREQ7` — Accounts whose weekly limit resets sooner are used first**:
  - _Outcome_: Among the accounts that may serve a new session (the hard exclusions, repository
    policy, entitlement, model access and admission of `MAS-INV1` all passed), Agent Harbor
    binds the session to the account whose weekly window resets soonest and still holds unspent
    quota, almost always. When that account cannot take the session (admission against its
    binding limit window, or a hard cap), the account with the next soonest reset takes it, so
    load spills in reset order. An account with no weekly reading, or with none of its weekly
    quota left, is not favoured by this requirement and is not excluded by it. All accounts of
    an agent are otherwise equally preferred: the operator holds no default accounts
    (2026-11-14), and a configured preference (`[credentials] default-accounts`, a preference
    tier that ranks above any score) would rank above this ordering, so the fleet configures
    none. The preference is a depletion preference in the sense of `MAS-CON3`: it never wins
    against the admission constraint, and a named account, a session's affinity and the
    repository policy are never overridden by it (`MAS-AREQ4`). It takes effect as soon as it
    ships; it has no staged introduction.
  - _Measure_ (the numbers are proposed; the operator confirms or changes them), over simulated
    traces and the backtest of the recorded fleet series
    ([`X14`](#mas-expiry)): (a) in at least 90% of the bindings chosen by scored selection or the
    load fallback, where two or more admitted candidates hold at least 10% unspent weekly quota and
    their weekly resets differ by at least 6 hours, the session goes to the candidate with the
    earliest reset, the remainder being bindings that admission or the cap blocked at that
    candidate; (b) by the `MAS-AREQ3` measure, the completed windows that ended with more than 5%
    unspent and were never limited number at most half the baseline's 4 of 47, so at most 2
    (manager correction 2026-11-16; the 7 of 47 below counts every never-limited window below
    100%). The count is the measure; reported beside it and not a threshold are the unspent weekly
    quota at the window's end summed over the backtest's completed windows, over its baseline
    (`FM-23`), and the completed windows that ended below 100% and were never limited (baseline 7)
    (manager's answer 2026-11-17; before, (b) required both the count and `FM-23` at most 0.5);
    (c) the 5-hour limit rate stays
    within the bound of `MAS-AREQ2`; (d) the average number of live sessions per
    account-hour of an account with under one day to its weekly reset and unspent quota is at
    least twice that of an account with four to seven days left.
  - _Baseline_ (the fleet, 2026-11-14; from the proxy's Prometheus series
    `ah_llm_proxy_account_window_utilization_ratio`, `ah_llm_proxy_account_window_reset_timestamp_seconds`
    and `ah_llm_proxy_account_live_sessions`, 2026-11-02 to 2026-11-14; **proxy-hosted sessions
    only**, local launches that bypass the proxy are not in it; the end-of-window readings may lag):
    of 47 completed weekly windows with a known end, 40 ended at 100% and limited and 7 ended
    below 100% and were never limited (utilization 0.70 to 0.99 at the end, 0.83 account-weeks
    unspent in all); for Claude accounts with under 50% of the weekly quota spent, the average live
    sessions per account-hour were 6.9 with under a day to the reset and 6.4 with four to seven
    days left, so the load was flat across days-to-reset.
  - _Rationale_: Quota left at the weekly boundary is lost, and the baseline shows no preference
    for the accounts nearest it; a soft additive score that the 5-hour risk term can outweigh does not decide among accounts, so the requirement asks for an ordering rather than a weight.
  - _Observation_: `ah credentials status` and the WebUI show, per account, the weekly reset, the
    unspent share and, for a binding, whether the reset ordering decided it; a metric of bindings
    by days-to-reset bucket; the unspent share per completed window.

<a id="mas-constraints"></a>

**Constraints on every design** (stated by the operator; they bind with the authority of the
requirements and are not mechanisms):

- **`MAS-CON1` — Same outcomes at both selection sites.** A launch placed by the local launcher
  and one placed by the remote proxy host (gap G1 of
  [Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)) get the same
  answer from the same inputs, up to the transport differences that the test strategy lists, and
  every requirement above holds at both.
- **`MAS-CON2` — Metadata only, tenant-scoped, no credentials.** Selection and planning use
  counts, model ids, account ids and times; they never read a credential, a response, or
  repository content, and one tenant's inputs never change another tenant's decisions or reveal
  its usage. The one text-derived input is the description of a task or campaign that the operator
  typed, and only when the operator enables it: its processing is set by the operator's configuration (operator, 2026-11-14, OD-6): the words need not be hashed, and embeddings or language models, local or external, may read them. It is off unless the operator enables it, it is tenant-scoped, it is retained for a bounded time, and it appears in no log, metric or audit event unless the operator configures that ([Burn estimator](#mas-burn), privacy rules). Text goes to an external model, and so leaves the organization, only when the operator configures it. _Superseded: the rule that the text is reduced to keyed hashed counts on the machine that holds it, which was the recommendation while the question was open._
- **`MAS-CON3` — Priority order when outcomes conflict.** Launch liveness and policy
  (`MAS-AREQ4`) first, then 5-hour safety (`MAS-AREQ2`), then model access (`MAS-AREQ1`), then
  depletion speed (`MAS-AREQ3`, and the expiry ordering of `MAS-AREQ7`). A preference for
  depletion, including a boost for an overdue account and the reset ordering, never wins against
  the 5-hour constraint. For an account with no 5-hour limit the admission constraint is its weekly
  one (`MAS-AREQ9`), at the same place in this order.
- **`MAS-CON4` — Review-bench inputs are optional.** The planner works without any review-bench
  forecast ([Extension point](#mas-extension)) and accepts it when present.
- **`MAS-CON5` — Running sessions are not moved.** An account's prompt cache lives with the
  account, so no mechanism above moves or evicts a running session; they bind new sessions only
  (RAR-AREQ6).

<a id="mas-invariants"></a>

#### Added requirement: an account's standing and its reason are recorded (`MAS-AREQ8`) `[status:proposed]`

`MAS-AREQ8` was added on 2026-11-15 after the operator reported two accounts the provider had
suspended for an expired payment (`account-A`, `account-B`), one of them
marked disabled in the vault with no reason, the other reading as an ordinary available account in
the fleet view ([issue](../issues/2026-11-15-account-standing-has-no-recorded-reason.org)). It
changes none of `MAS-AREQ1`..`MAS-AREQ7`.

- **`MAS-AREQ8` — An account's standing and its reason are recorded**:
  - _Outcome_: Every account has a durable standing: `active`, `suspended`, `payment_expired`,
    `disabled`, `credential_revoked` or `unknown`, with a reason code, a secret-free detail, the
    time it began (`since`) and its source (the provider's usage body, a `403` fault, the second
    channel, or the operator). It is set from those sources automatically and by the operator, and
    cleared only when the provider says the account is active again, never by a successful call to
    another endpoint. A standing other than `active` is a hard exclusion of `MAS-INV1` stage 1,
    distinct from a quota limit: it has no reset time, is never shown as "available in ...", and the
    reason is the binding's `selection_reason` and the picker's `disabled.reason`. The standing is
    shown by `ah credentials status` and `list`, the REST picker and the exporter, and an account
    that is not active is excluded from the expiry preference of `MAS-AREQ7` and from the unspent
    limits loss measure.
  - _Measure_ (numbers proposed): (a) every account in the fleet registry whose provider answers
    suspended, payment expired or disabled carries a non-`unknown` standing within one health
    window of the first such answer; (b) zero bindings to an account whose standing is not
    `active`; (c) zero accounts that read as available while their standing is not `active`.
  - _Rationale_: a suspended account that reads as a quota limit or as available misleads the
    operator and the planner, and a disabled mark without a reason cannot be audited or cleared.
  - _Observation_: `ah_llm_proxy_account_standing{agent,account,state}` (1 for the current state),
    the standing line of `ah credentials status`, the count of exclusions by reason.

<a id="mas-areq9"></a>

#### Added requirement: accounts without a 5-hour limit are admitted on their weekly window (`MAS-AREQ9`) `[status:approved]`

`MAS-AREQ9` was added by the operator on 2026-11-17 and approved by the operator the same day
(the requirement; its measure numbers, the weekly reserve, the plan-tier question and the meaning of
"complete a session" are pending decisions, [`OD-36`..`OD-41`](#mas-areq9-decisions)). It changes
none of `MAS-AREQ1`..`MAS-AREQ8`. The operator's words: "Recently Claude Code removed the 5 hour
limits on certain accounts that are on the previous $200 maxs plan (now called ultra). These
accounts are called "verified" by Anthropic. If anything they should have a higher cap. The risk
there is launching so many sessions that none completes before the weekly limit is hit. Our
estimator/stats of session consumption can potentially help here". The requirement is an outcome
with a measure; the mechanism that meets it is [Weekly-window admission](#mas-weekly-admission),
which is design and replaceable.

- **`MAS-AREQ9` — An account with no 5-hour limit is admitted on its weekly window**:
  - _Outcome_: For a candidate whose 5-hour limit state is `absent`
    ([AL48-SEL](#al48-sel-account-selection-reads-an-absent-5-hour-limit-account-limits-al52): no
    5-hour window is reported for it, a "verified" Claude Code account in the operator's words), the
    admission stage of `MAS-INV1` tests the weekly window, which is its binding window, in place of
    the 5-hour window that it does not have. A new session is admitted on such an account only if the
    account's remaining weekly quota, less a reserve, covers the expected weekly consumption of its
    live sessions and of the new session up to the earlier of their end and the weekly reset, so
    that the sessions on the account can finish before its weekly limit is hit. The per-account
    cap of such an account is a fail-safe upper bound above the shipped cap of 2 and, where the
    measure allows, above the 25 of the fleet's 5-hour-limited accounts; the account is never
    capped lower than an account of the same agent that has a 5-hour limit unless its weekly
    headroom says so. The session-burn estimator of
    [`MAS-AREQ2`](#mas-areq2) and the planner (the burn ladder and the recorded per-session
    consumption) supply the expected consumption. An account passes all its active windows at
    admission (operator, 2026-12-26). One that reports a window of 24 hours or less (for `absent`,
    one other than the superseded `rolling_5h` row) is gated on that window as before and on its
    weekly window too, and is admitted only when both gates admit it. _Proposed:_ the load it
    reports is the larger of the two, and a weekly window without a usable reading adds no gate. In
    every other respect an account whose state is `unknown` reads as before AL48. Nothing is stored
    to mark an account "verified": the window that gates it follows from the readings, so the gate
    returns to the 5-hour window by itself if the provider restores the limit.
  - _Measure_ (the numbers are proposed, the operator confirms them, `OD-36`), over simulated
    traces and the backtest of the recorded fleet series (`X15`), for accounts whose 5-hour state is
    `absent`: (a) the sessions that are live on such an account when its weekly limit is hit
    (interrupted sessions) are at most half the baseline's per account-week; (b) at least 95% of the
    sessions admitted on such accounts end before the weekly limit of the account is hit; (c) there
    is no binding at which admission refused every `absent` candidate while one of them had weekly
    headroom for the session by the estimator at the same quantile; (d) the measures of `MAS-AREQ7`
    and `MAS-AREQ2` (the 5-hour limit rate of accounts that have one) hold with this stage
    in place.
  - _Baseline_ (unverified, the fleet, 2026-11-17: the proxy's Prometheus series
    `ah_llm_proxy_account_window_utilization_ratio` has no `window="rolling_5h"` series for 8 of the 26
    Claude accounts that report any window (the account names are private fleet data and are not recorded here);
    `ah_llm_proxy_account_live_sessions` shows 30, 28 and 26 live sessions for three of those 8 accounts,
    above the cap of 25 the
    fleet configures: the cause is not established and is part of the `X15` evidence; the removal of
    the 5-hour limit for verified Ultra accounts is recorded by AL48
    ([Account-Limits-Dashboard.md § Accounts with no 5-hour limit](Account-Limits-Dashboard.md#accounts-with-no-5-hour-limit-al48-operator-2026-11-03),
    from the Anthropic announcement of 2026-10-30) and restated by the operator on 2026-11-17, and
    which of the fleet's accounts are verified is not established here; proxy-hosted sessions only).
    The baseline the measures compare with is the behavior before the weekly gate: the interim rule
    of `OD-40`, which gave an account with no window of 24 hours or less and a fresh weekly reading
    the configured cap with no weekly test, and the shipped cap of 2 otherwise. In the replay of the
    recorded series (`X15`) ten of 29 accounts have no usable 5-hour reading (no `rolling_5h`
    spending that the replay can fit a rate to; the series carries no 5-hour marker, so the replay
    gives them no `rolling_5h` row, their derived 5-hour state is `unknown` and the weekly gate
    decides them while their weekly reading is fresh). The replay measures the baseline through the
    library as the weekly rule with no reserve (`R0` = 0 and no floor), which refuses only within
    about one point of the weekly limit and reproduces the interim rule's `MAS-AREQ7` numbers of
    EWS6 exactly; at the fleet's cap of 25 it interrupts 11.3 sessions per account-week of those
    accounts and 96.8% of the sessions bound to them end before the weekly limit (EWS9 Notes of
    2026-11-26). Before the interim rule these accounts were held at the shipped cap of 2, which
    was the main cause of the misses of `MAS-AREQ7` measures (a), (b) and (d) at cap 25 with
    admission on (EWS6, 2026-11-16).
  - _Rationale_: An account with no 5-hour limit can take far more concurrent sessions than one
    with it, so a cap of 2 starves it and the expiry ordering that depends on it; but its only
    binding limit is the weekly one, and a burst of sessions that exhausts the week before they
    finish wastes their consumption and strands the work. The admission rule has to ask the question
    of the window that binds.
  - _Observation_: `ah credentials status` and the WebUI show, per account, which window gates it
    (`five_hour` or `weekly`), the weekly headroom the gate used and, for a refusal, the reason; a
    metric of admissions and refusals by gating window; interrupted sessions at a weekly limit.

#### Added requirement: live load counts a session until 3 hours after its last inference (`MAS-AREQ10`) `[status:approved]`

`MAS-AREQ10` is the operator's decision of 2026-12-01, relayed by the selection-and-accounts manager
after LSM8 D13 (milestones/2026-11-15-Loss-Metrics.milestones.org) found the remote proxy counting
295 live sessions against a cap of 25 per account while its inference rate matched roughly 90
working sessions. The operator's words: "I think we can consider a session truly idle after 3 hours
of no inference". It changes the live load that `MAS-AREQ2`'s per-account cap and the scored
selection count, and none of `MAS-AREQ1`..`MAS-AREQ9`. The 30-minute grace for a session that has
made no inference request yet is the manager's proposal, not the operator's words, and is
`[status:proposed]` within this approved requirement.

- **`MAS-AREQ10` — A session is live load until 3 hours after its last inference**:
  - _Outcome_: A capture session counts toward its account's live load (the
    `max-concurrent-per-account` cap and `concurrent_sessions` of the scored selection) while it is
    open and its last **inference** request is less than 3 hours old. Only an inference request
    (one that reaches the provider's inference endpoint and is answered) moves that time; an auth
    answer, a local refusal, a tunnel bind or re-bind and any other non-inference request does not.
    A session that has made no inference request counts for 30 minutes after it was issued
    (proposed). The time survives a proxy restart with the session: the proxy keeps it in a file of
    its own beside the session's record, so a proxy rolled back to a version that does not know it
    still loads the record (a missing or unreadable file counts as no inference yet). The continuing affinity of an
    AH session (Remote-LLM-Proxy-Account-Selection.md step 3) is unchanged. The cap of 25 is
    unchanged.
  - _Rationale_: a session waiting for its user is not load on the account, and a session that
    only reconnects or answers auth requests is not working; counting either against the cap
    turns working accounts away (LSM8 D13).
  - _Observation_: `ah_llm_proxy_account_live_sessions{agent,account}` counts by this rule;
    `ah_llm_proxy_account_live_sessions_by_idle{agent,account,idle}` (EWS14 D4, approved by
    observability-mgr on 2026-12-07) shows how many of them are within 5 minutes (`lt_5m`), 30
    minutes (`lt_30m`) and 3 hours (`lt_3h`) of their last inference, in cumulative buckets; a
    session live only by the grace is in none (Remote-LLM-Proxy.md, the metrics table).

#### Design invariants (structural, must hold in any implementation)

These are design, not requirements: they are the structural properties that the requirements and
constraints force, stated so that they can be tested directly on any implementation
(`SEL-P-*` and `SEL-T-*` ids are defined in the
[test strategy](Account-Selection-Test-Strategy.md#sel-properties)).

| ID          | Invariant                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | Serves             |
| ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------ |
| `MAS-INV1`  | **Lexicographic composition.** A launch is decided in this order: (1) hard exclusions, named account, affinity, repository policy and tenant scope; (2) 5-hour admission; (3) reserve tier; (4) score. A later stage only reorders what the earlier stages left; it never adds a candidate.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | CON3, AREQ2, AREQ4 |
| `MAS-INV2`  | **The 5-hour constraint dominates every boost.** No score term, boost, hold release or concentrate-to-unlock can admit a candidate the admission stage rejected. The only exception is the explicit, reasoned fail-open of `MAS-INV6`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | CON3, AREQ2, AREQ3 |
| `MAS-INV3`  | **New bindings only.** Admission, holds and boosts decide the account of a session being bound or re-bound; a bound session is never moved, evicted or re-scored by them.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | CON5               |
| `MAS-INV4`  | **Fail open on missing information.** Missing, stale, unparsable, unauthorized or contradictory input makes a mechanism contribute its documented neutral value; it never refuses a launch by itself. With no usable 5-hour telemetry the per-account concurrency cap is the admission rule.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | AREQ4, AREQ2       |
| `MAS-INV5`  | **Policy and operator choices are never overridden.** A named account, the affinity of a session still live on its account and the repository policy are outside every mechanism. A binding made without admission still counts as load for later launches. The one exception is a session-affinity binding to an account that cannot serve the need, which is re-bound with an explanation (OD-21). A hint that starts a new session (an affinity record of a session no longer live, the conversation record, the device's `associated_account`, and at the local launcher a task's account hint and the configured default account) is a preference: it never binds an account at its concurrency bound or one the admission stage refused (manager's direction, 2026-11-17). | AREQ4, CON5        |
| `MAS-INV6`  | **Liveness shape.** An interactive launch is never refused: when no account passes admission the launcher shows the interactive gate (proceed on the least harmful account with a warning, wait until the eta, or exit; with no terminal the choice is asked through the client or a daemon notification and the launch proceeds with the warning only after a timeout; OD-25). A scheduled or automated launch is queued or moved, with a cause and an expected end, within a bound; after the bound it is launched with a flag, except an automated launch whose only candidates are entitlement-unknown, which stays deferred and reported (OD-19).                                                                                                                           | AREQ4              |
| `MAS-INV7`  | **One library, two sites, deterministic.** Admission, planning and ranking are pure functions of explicit inputs (including the gate-closed rows and the previous holder set) and an injected clock; the local launcher and the proxy host call the same entry points; the same inputs give a byte-identical decision and reason.                                                                                                                                                                                                                                                                                                                                                                                                                                                | CON1               |
| `MAS-INV8`  | **Every decision is explained and uses metadata only.** The decision names its reason, the plan epoch and the admission outcome; no input is content.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | CON2               |
| `MAS-INV9`  | **Quota is counted once.** Reserved quota is subtracted from the discretionary view exactly once, and a reserve never exceeds the account's capacity or the configured share.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | AREQ1              |
| `MAS-INV10` | **Bounded influence.** Every boost has a finite bound; one observation source, one session, or one tenant has a bounded influence on any decision; a fabricated observation cannot add an account to the permitted set.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | CON2, AREQ4        |
| `MAS-INV11` | **Idempotent plan.** The same inputs produce the same plan; a change below the applied-change threshold is not applied.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | AREQ1              |
| `MAS-INV12` | **Unreachable targets are reported, not chased.** A depletion target that the 5-hour constraint makes unreachable is reported with its attainable time and the mechanism follows the attainable schedule instead.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | AREQ3              |
| `MAS-INV13` | **Idempotent opening.** A launch or capture-session opening is idempotent on its AH session id: a repeat returns the existing binding and counts once as load; a denied or deferred attempt changes nothing except the gate row and the audit log. Locally, the admission test and the registration of the admitted session in the live set are one atomic step per account.                                                                                                                                                                                                                                                                                                                                                                                                     | AREQ2, AREQ4       |
| `MAS-INV14` | **Plan lineage is monotone.** A plan carries `(owner, term, epoch)`; a site applies a plan only if its `(term, epoch)` is greater than the one it applied from the same owner or its term is greater, never combines the holds of two owners, and ignores a plan from a superseded term.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | AREQ1, CON1        |
| `MAS-INV15` | **Bounded state, bounded influence of removal.** The selector's state is O(accounts + live sessions + models + queued requests) with a configured queue depth; a removed, disabled or expired account leaves no hold, gate row, plan row or queue reservation after the next event.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | AREQ4              |

`MAS-INV4` (fail open on missing information) is refined, for entitlement only, by `MAS-INV17`
([Entitlement gating](#mas-entitlement)): an unknown entitlement for a need that requires a known
one is not a neutral input, and the escalation keeps `MAS-INV6` intact for interactive launches.

**Amendments approved by the operator, 2026-11-14** (OD-19, OD-21 and OD-25 of the [decision table](#mas-operator-decisions); the rows above carry them): `MAS-INV6` launched a scheduled or automated launch with a flag after the bound, which `MAS-INV17` forbids when the only candidates are entitlement-unknown, so its bound clause excepts entitlement-unknown, which stays deferred and reported; `MAS-INV5` kept a session-affinity binding outside every mechanism, which the affinity row of the entitlement table does not honor for a binding that cannot serve, so it excepts a binding to an account that cannot serve the need; and the interactive clause of `MAS-INV6` is the interactive gate of OD-25.

**Banked reset credits** (decided by the operator 2026-11-14 as OD-28 to OD-35; the mechanism numbers are hypotheses) add `MAS-INV22`..`MAS-INV27` (passive reads never reserve or claim; claims gated by mode and actor; one owner, one open claim, one id; a claim re-derives the calendar; banked supply is a conservative read-only fact; no wasted or perturbing claim). They are defined with their design in [Banked reset credits](#mas-reset-credits) and tested in the [test strategy](Account-Selection-Test-Strategy.md#sel-reset-credits). They change none of `MAS-INV1`..`MAS-INV21`.

<a id="mas-design"></a>

#### Proposed design (hypotheses to be validated)

Everything from here to [Verification strategy](#mas-verification) is proposed design. Its numbers
(0.9, 1.5, 5%, 2 days, the weights) are starting points for the experiments of
[Experiments](#mas-experiments), not commitments. Each subsection says which requirement it
serves; the [Design element register](#mas-register) lists the hypothesis, validation, threshold
and fallback of every mechanism.

<a id="mas-access-map"></a>

#### Model-access map

Serves: MAS-AREQ1.

The **access map** answers "which `(account, model)` pairs can be served, under which window, at
what plan". One row per `(org_id, account_id, model_id)` in a new `account_model_access` table of
the daemon database (written in the pattern of the AL tables: `org_id`, Unix-millisecond times,
`CHECK`ed enumerations):

- `access`: `granted`, `denied` or `unknown`;
- `window_scope`: the `account_limit_windows.scope` that binds the model, or `''` when the model
  shares the account-wide window (a shared window couples the model to every other model the
  account serves);
- `source`: `operator`, `observed_denial`, `limit_scope`, `observed_use`, `plan_entitlement`;
- `plan_tier`, `observed_at_ms`, `expires_at_ms` (denials expire after 7 days so that a
  re-subscribed account is rediscovered without a probe).

Sources, strongest first (the first that applies decides `access`):

1. **Operator**: `models` / `exclude-models` on the account in `accounts.toml`.
2. **Observed denial**: a model-not-available response through the account (provider error class,
   never a rate limit), recorded by the proxy and the launchers. Metadata only. A later `2xx` for
   the model through the account, or a plan-tier change, clears it before its expiry.
3. **Limit scope**: a per-model window in `account_limit_windows`: Claude `weekly/opus`,
   `weekly/sonnet`, a Gemini `<modelId>/<tokenType>` bucket, a Codex `additional_rate_limits[]`
   limit. Its presence grants the model and names `window_scope`.
4. **Observed use**: a request for the model served `2xx` through the account within 30 days.
5. **Plan entitlement**: `plan_tier` (from `account_credential_facts` / the AL12 collectors: Codex
   `plan_type`, Gemini `paidTier.id`, the Claude tier) looked up in a versioned plan-to-model
   catalog shipped with Agent Harbor. A catalog entry is a hint (`unknown` when the plan is not
   listed), never a denial.
   _(Refined by [Entitlement gating](#mas-entitlement): for a fresh label the catalog `denied` is a
   denial for the `MAS-AREQ6` gate and for supply, while an unlisted plan stays `unknown`.)_

The map is maintained by the daemon next to the limit collectors: it is updated when an
observation, a plan tier or a served request changes it, and discovery never spends model quota
([AL-AREQ11](Account-Limits-Dashboard.md#al-areq11-collecting-limits-spends-no-model-quota)).

**Model identity.** `model_id` is a canonical, provider-qualified id (for example
`anthropic/orion-max`); aliases (`opus`, dated snapshots, a Gemini `modelId`) resolve to it through
one versioned alias table kept with the plan-entitlement catalog. An unresolvable name is kept
verbatim as its own id and never merged with another, so a wrong alias costs forecast quality, not
access. A model that two agents can launch is one `model_id`, and its pool then spans the accounts
of both agents.

**Eligible pool.** $\text{Pool}(M)$ is the set of accounts with `access = granted` that pass the
hard exclusions of `Auto` and the repository policy of the session being planned
(RAR-AREQ1/2: the policy classes are planned jointly, see [Placement](#mas-placement)).

**Scarce model.** $M$ is _scarce_ when $|\text{Pool}(M)| \le k$ (`scarce-pool-max`, default 2) or
when the planner's floor $F_M(\text{now}) > 0$. The first test is a cheap pre-filter that decides
which models get a forecast; the second is the definition that matters. A model whose floor is
zero imposes nothing.

**Partial information never fails closed for access.** `unknown` is never an exclusion and never counted as
supply: it keeps today's behavior for the account, and the reserve is computed on `granted`
accounts only (conservative for the model, neutral for the others). A model with no `granted`
account, no calibrated capacity ([Capacity units](#mas-forecast)) or no usable forecast has no
plan, and selection is exactly the current `Auto`, with the `model_access_unknown` audit note; the
status surfaces report such a model as unplanned ([Observability](#mas-integration)), never as protected.

_Research flag (2026-10-25, [C2, C3](#mas-research)): the map's `access` cannot say that a model is
reachable only by paying usage credits (Claude Fable and the 1M-token context, by plan and seat) or
only after an administrator enables it (ChatGPT Enterprise and Edu, Claude Enterprise). Add an
`access_basis` (`included`, `credits_only`, `admin_enabled`) next to `access`; `credits_only` is neither a
candidate nor supply unless the operator opts in, and `admin_enabled` stays `unknown` until a listing or
a denial says otherwise. Source 2 (observed denial) also needs a classifier that does not exist yet.
In practice the scarcity of a model comes from source 3 (a per-model limit window) far more often than
from source 5 (the plan catalog), which stays a weak hint._

<a id="mas-entitlement"></a>

#### Entitlement gating (design for `MAS-AREQ6`)

Serves: MAS-AREQ6, MAS-AREQ1, MAS-AREQ4, MAS-CON1, MAS-CON2, MAS-CON5.

Everything here is proposed design for [`MAS-AREQ6`](#mas-areq6): the contract, the catalog, the
fail-closed rule, the numbers and the names are hypotheses to be validated by the tests of the
[test strategy](Account-Selection-Test-Strategy.md#sel-entitlement) and the experiments `X11` and
`X12`, with records `E21`..`E24` in the [register](#mas-register). The account-limits campaign
implements the capture, storage, refresh and display
(its non-goal AL-AREQ8 stands: that campaign supplies the data and shows the reason, and this
spec owns what selection does with them). Plan labels such as `free`, `plus`, `pro` and `promax` are the labels the operator named for
ChatGPT; every account name, model name and catalog value below is an invented fixture, and the
values marked unverified must be confirmed against the providers before they ship.

**Entitlement is the prerequisite of model access.** The [access map](#mas-access-map) answers
"which `(account, model)` pairs can be served"; entitlement answers the question before it,
"does this account's plan include this agent, and this model, at all". An account that is not
entitled to a need does not reach the model, so for that need it is neither a candidate nor
supply. The two compose: entitlement is a hard eligibility stage in front of every access, 5-hour
and reserve stage (rule 0 of [Integration into selection](#mas-integration)).

**The entitlement fact**

One logical record per `(org_id, account_id, device_id)`, stored by account-limits next to the
existing `plan_tier` of `account_credential_facts` (whether as columns or a sibling table is
[question 37](#data-contract-questions-for-account-limits)):

| Field            | Meaning                                                                                                                                                                                          |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `plan_label`     | The provider's plan name as one short token (`^[a-z][a-z0-9_-]{0,31}$`; anything else is stored as nothing and read as `unreadable`). The only field of a claim, credential or body that is kept |
| `source`         | `id_token_claim`, `oauth_credential`, `usage_body`, `tier_endpoint`, `model_listing`, `observed_denial`, `operator`                                                                              |
| `as_of_ms`       | When the signal says the label was true: the id token's `iat`, the poll time of a body, the write time of a credential; never the time we read it                                                |
| `read_at_ms`     | When Agent Harbor read it. Freshness is computed from `as_of_ms`, because re-reading an old file does not make its label newer                                                                   |
| `previous_label` | The label before the last change, with `plan_changed_at_ms`, for the status line "plus to free, 3 h ago"                                                                                         |

Privacy ([`MAS-CON2`](#mas-constraints), AL-AREQ6): the claim object of a ChatGPT id token also
carries account and organization identifiers, and a Claude credential holds the tokens themselves;
the reader keeps the label and the two times and discards the rest in the same function. A JWT is
decoded without signature verification, as AL6 does, only to read these fields; the label is
therefore a hint about the local store, and the provider's own answer to a request (an
entitlement-class denial) outranks it. No log line, audit event, metric label, answer or status
output contains a token, a cookie, a claim body or an identifier read from a claim.

**Signal contract per provider**

| Provider (agent)     | Signal                                                                                                                                                                                        | Read from                                                                                                     | As-of                             | Refreshed                                                                                             | Status                                                                                                  |
| -------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------- | --------------------------------- | ----------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| ChatGPT (Codex)      | id token claim `https://api.openai.com/auth`, field `chatgpt_plan_type` (`free`, `plus`, `pro`, `promax`, `team`, ...)                                                                        | The stored Codex login (`auth.json` `tokens.id_token`) or the proxy host's custody copy; AL6 already reads it | `iat` of the id token             | With every token refresh (the refresh answer carries a new id token); also on `ah credentials verify` | Claim named by the operator and read by AL6; label set and change latency unverified (questions 33, 39) |
| ChatGPT (Codex)      | `plan_type` of the usage poll (`openai_chatgpt.wham_usage`, AL12b) and the `x-codex-*` limit headers already recorded                                                                         | The collector's facts row                                                                                     | The poll or response time         | Every poll (about 10 min while a session runs, otherwise the AL12b cadence)                           | Corroboration and a fresher label; the headers can only contradict, never grant                         |
| Claude (Claude Code) | `subscriptionType` in the OAuth credential (`claudeAiOauth`)                                                                                                                                  | The stored credential (file, keychain or custody copy)                                                        | Write time of the credential      | At login, and on refresh only if Claude Code rewrites it (unverified, question 34)                    | Read today by AL6; the usage body names no plan                                                         |
| Claude (setup token) | none: a setup token carries no `subscriptionType`                                                                                                                                             | The credential kind                                                                                           | Mint time                         | Never                                                                                                 | The catalog row for the kind states the grant; unverified (question 44)                                 |
| xAI (Grok)           | Proposed: (a) a subscription label in the Grok login file or the account endpoint, if one exists; (b) for an API key, the model listing of the key (`models` endpoint), which spends no quota | `$GROK_HOME/auth.json`; the listing request                                                                   | File write time; the listing time | Every poll of the listing                                                                             | **Unverified proposal**: whether either exists is question 35                                           |
| Google (Gemini CLI)  | Proposed: Code Assist tier from `loadCodeAssist`, `paidTier.id` when present, else `currentTier.id`; for an AI Studio key, the model list                                                     | The collector's facts row (AL12b stores the tier as `plan_tier`)                                              | The call time                     | Every poll                                                                                            | Tier read exists in AL12b; its use as an entitlement and the label set are **unverified** (question 36) |
| Google (agy), others | none known                                                                                                                                                                                    | not applicable                                                                                                | not applicable                    | not applicable                                                                                        | `not_gated` until a signal is defined (question 44)                                                     |

Providers with no plan signal, and credential kinds for which a plan is not the gate (an API key
is billed per use), carry `requires_known = false` in the catalog: their state is `not_gated`, which
selection treats exactly as today, and `ah credentials status` says so instead of implying a
check. Gating is therefore exact where a signal exists and honestly absent where it does not, for
every provider in the registry.

_Research update to the signal contract (2026-10-25, [C1, S2](#mas-research))._ The order of the rows
above is not the order of trust. For ChatGPT, the polled `plan_type` of `wham/usage` (a required field
of the payload) and `GET wham/accounts/check` (a per-account plan that Codex's client documents as
independent of token claims) are the **primary** signals: the id-token claim is frozen at issue, Codex
refreshes the token only when the access token is within 5 minutes of its expiry, and a refresh answer
may carry no id token, so the claim is the fallback and its age is bounded only by the access-token
lifetime (not found; probe P1). For Claude,
`GET /api/oauth/profile` (observed in Claude Code's traffic, needs the `user:profile` scope, rejects a
setup token) is a better source than the stored `subscriptionType`, which Agent Harbor's refresh never
rewrites and which third-party reports show misreporting for some subscribers; capture
`rateLimitTier` as well. For Gemini the label is `paidTier.id` else `currentTier.id`, the id set is
open, and the CLI tells Ultra by tier name. For xAI no plan signal was found. The fact is stored per
source with its own `as_of`, and the state function uses the freshest non-contradicted source. Labels
are lowercased and trimmed before the label check, and the catalog resolves aliases.

**The plan catalog (data, not code)**

A versioned table shipped inside Agent Harbor, with an optional operator overlay file
(`catalog-overlay`). It maps `(provider, credential_kind, plan_label)` to the agents and models the
plan grants. Updating it is a data release; selection code does not change when a plan is added.
An invalid overlay is ignored with an alert and the embedded table decides (a broken overlay never
strands anything). Values below are an unverified fixture:

```toml
# entitlements.toml (fixture; every value is unverified until confirmed per provider)
[catalog]
version = 1

[[plan]]
provider = "openai-chatgpt"
kind = "rotating-token"
label = "free"
agents = { codex = "denied" }          # the agent itself is not granted
verified = false

[[plan]]
provider = "openai-chatgpt"
kind = "rotating-token"
label = "plus"
agents = { codex = "granted" }
models = ["orion-mini"]                # granted
models_denied = ["orion-max"]          # not granted; unlisted models are "unknown"
verified = false

[[plan]]
provider = "openai-chatgpt"
kind = "rotating-token"
label = "pro"
agents = { codex = "granted" }
models = ["orion-mini", "orion-max"]
verified = false

[[plan]]
provider = "anthropic"
kind = "rotating-token"
label = "pro"
agents = { claude = "granted" }
verified = false

[[plan]]
provider = "anthropic"
kind = "long-lived-issued-token"
label = "setup-token"                  # pseudo label: the kind states the grant
agents = { claude = "granted" }        # only a subscription can mint one (unverified)
verified = false

[[plan]]
provider = "openai-chatgpt"
kind = "static-key"
label = "*"
requires_known = false                 # an API key is not gated by a plan
```

_Research on the fixture (2026-10-25, [S1](#mas-research))._ The fixture stays invented, but two of its
premises are not supported. The official Codex pricing page says Codex is included in the Free and Go
plans with a narrower model set (the page lists one model for them and two for Plus), so a `free` row that denies the agent is probably wrong and the gating is
by model; and Plus, Pro and Business share a model set that differs in limits and speed mode, so
`orion-max` for `pro` only does not follow from the documents. The catalog should also carry capacity
facts (for example a documented daily request cap per Gemini tier) and a per-window reset rule
(`utc_calendar`, `pacific_calendar`, `account_fixed_weekly`, `elapsed_from_first_request`). A
Claude setup-token row may be marked verified for the agent grant (a paid plan is required, official).

Lookup `Grant(label, need)` returns `granted`, `denied` or `unknown`, in this order: an exact
`(provider, kind, label)` row, then the `*` row of the kind, else `unknown` (a label the catalog
does not list is `unknown`, never `granted`). Within a row: `agents[agent]` decides the agent
(`denied` makes every model `denied`); for a model need, `models_denied` then `models` (glob on the
canonical `model_id` of the [alias table](#mas-access-map)) decide, and a model in neither list is
`unknown`.

**Need and state**

A **need** is `(agent, model?)`: the agent always, and the model when one is `requested`
(`--model`, a repository or agent default, the session's current model). A model that is not named
is the agent's configured default, and when the session is `substitutable` an entitlement failure
at model level degrades the need to the agent alone and ranks the account by the model-need term
instead of excluding it. An account that is `not_entitled` to the requested model then serves the
session only with a model it is entitled to: the assignment names that model, the most likely one
of the session's `likely` list the account is entitled to, and the launcher starts the agent with it
in place of `requested`. An account entitled to no model of that list is excluded with its reason.
Whether a need **requires a known entitlement** is a property of the catalog
row (`requires_known`, default true where a row exists).

The **state** of an account for a need is a pure function of the fact, the catalog, the need, the
clock and two bounds, `max-age` $A$ (default 24 hours) and `grace` $G$ (default 48 hours), with
$\text{age} = \max(0, t - \text{as\_of})$ (an `as_of` more than one hour ahead of the clock is
dropped, as a future-dated reading is):

| Condition (first that applies)                                                                                                                                           | State                                                                                                                                                                             |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `requires_known = false`, or no row and no signal exists for the provider                                                                                                | `not_gated`                                                                                                                                                                       |
| An observation through the account for the need newer than `as_of`: an entitlement-class denial, or a request served `2xx` at most $A$ old; the newer of the two decides | denial: `not_entitled` (source `observed_denial`) until a reading with a later `as_of`; `2xx`: `entitled` (observed; contradicts a `denied` label, audit `catalog_contradiction`) |
| No fact, or `plan_label` unreadable                                                                                                                                      | `unknown` (`no_signal` or `unreadable`)                                                                                                                                           |
| Label not in the catalog, or `Grant` is `unknown` for the need                                                                                                           | `unknown` (`plan_unlisted` or `model_unlisted`)                                                                                                                                   |
| age at most $A$, `Grant` is `granted` or `denied`                                                                                                                        | `entitled` or `not_entitled`                                                                                                                                                      |
| age in $(A, A+G]$                                                                                                                                                        | `entitled_last_known` or `not_entitled_last_known`                                                                                                                                |
| age above $A+G$                                                                                                                                                          | `unknown` (`stale`)                                                                                                                                                               |

Two sources that disagree on the label are resolved by the newer `as_of`; within 5 minutes of
each other the more restrictive grant wins and the state carries `contradiction`. Facts from
several devices of one account (lineages are per executor) are merged by the same rule, because
the plan is a property of the account, not of the device.

**Fail-closed rule and the escalation that prevents a stranded launch**

The rule is **fail closed for a need that requires a known entitlement, with an explicit way
through for the operator** (this refines `MAS-INV4` for entitlement only; every other input still
fails open). By state and launch class:

| State                                     | Automated or scheduled launch                                                                                                                                                             | Interactive launch                                                                         | Named account (`--account`)                                       |
| ----------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ | ----------------------------------------------------------------- |
| `entitled`                                | Candidate                                                                                                                                                                                 | Candidate                                                                                  | Proceeds                                                          |
| `entitled_last_known`                     | Candidate, ranked after every fresh `entitled` candidate; a re-read is requested                                                                                                          | The same                                                                                   | Proceeds                                                          |
| `not_gated`                               | Candidate (as today)                                                                                                                                                                      | Candidate (as today)                                                                       | Proceeds                                                          |
| `unknown` (any cause)                     | Excluded. The launch is `Deferred` with the cause and an expected end (the next re-read), and is reported if it outlives `max-total-deferral`; it is never launched on an unknown account | Never picked while an entitled candidate exists. Otherwise offered (below)                 | Proceeds with a warning, counted as a forced launch               |
| `not_entitled`, `not_entitled_last_known` | Excluded                                                                                                                                                                                  | Excluded. Never picked and never offered as a default; reachable only by naming it (below) | Proceeds with a warning `entitlement_override`, counted as forced |

**Bounded staleness.** Freshness is only ever lost by age and regained only by a reading with a later
`as_of`, so a stale label cannot silently become authoritative: an `entitled` label older than
$A+G$ (72 hours by default) is `unknown`, and so is a `not_entitled` one (the account is then
offered to an interactive operator with the label and its age shown, never auto-selected). Before
a stale or last-known state is used, selection requests a re-read of the stored credential, which
is local and spends no model quota; if the access token is near expiry the existing refresh path
runs (never a login, never a prompt, AL-AREQ7). One bound serves both directions: a late downgrade and a late upgrade are both limited by the
re-read interval, and a downgrade that slips through costs one failed launch, which the provider's
denial turns into `not_entitled` at once.

**Escalation for an interactive launch** (explain, offer, never silently pick), in order:

1. Re-read each excluded `unknown` or last-known account now. If one becomes `entitled`, proceed.
2. If any candidate is `entitled` or `entitled_last_known`, the normal stages decide among them.
3. Otherwise the answer is the non-account result `EntitlementUnsatisfied`, which lists every
   account with its reason ([vocabulary](#mas-entitlement-reasons)), `unknown` accounts first (best
   last-known first), then `not_entitled`, and offers: (a) **confirm** one `unknown` account
   (reason `EntitlementUnknownConfirmed`, audit event); (b) **name** any account with `--account`
   (the operator's own choice, reason `EntitlementOverride`, counted as forced); (c) a
   **substitute** model or agent when the session is `substitutable`; (d) **wait** for the next
   re-read, bounded; (e) abort.
4. An interactive launch (an operator started it) that has no terminal to ask on uses an `unknown`
   account (best last-known first) with a warning on standard error and an audit event, so it is
   never stranded by an unreadable label. This is the only automatic use of an `unknown` account;
   it is audited and counted as forced, and an automated or scheduled launch never takes it (table
   above). When only `not_entitled` accounts remain, the launch ends with the distinct
   exit status `no_entitled_account` and the same listing, and `--account NAME` is the way
   through.

An interactive operator can therefore always start a session, and the one thing that cannot happen
is the silent choice of an account the plan is known not to serve.

<a id="mas-entitlement-reasons"></a>

**Exclusion reasons shown to the operator**

Fixed vocabulary, payload-free kinds with the payload fields in brackets. `ah credentials status`
and the WebUI show the kind, the plan label, the need and the age; the same kind is produced at
both sites.

| Reason                               | State             | Meaning                                                                            |
| ------------------------------------ | ----------------- | ---------------------------------------------------------------------------------- |
| `entitlement_plan_lacks_agent`       | `not_entitled`    | The plan [label] does not grant the [agent]                                        |
| `entitlement_plan_lacks_model`       | `not_entitled`    | The plan grants the agent but not the [model]                                      |
| `entitlement_denied_observed`        | `not_entitled`    | The provider denied the agent or model through this account [since]                |
| `entitlement_unknown_no_signal`      | `unknown`         | No label has been read for an account whose provider has a signal                  |
| `entitlement_unknown_unreadable`     | `unknown`         | The credential or body could not be read, or the label failed the label check      |
| `entitlement_unknown_stale`          | `unknown`         | The last label is older than $A+G$ [age, last label]                               |
| `entitlement_unknown_plan_unlisted`  | `unknown`         | The label is not in the catalog [label]                                            |
| `entitlement_unknown_model_unlisted` | `unknown`         | The plan is listed but says nothing about the [model]                              |
| `entitlement_contradiction`          | state with a flag | Two sources disagreed within 5 minutes and the more restrictive was used [sources] |

Non-exclusions are shown too: `entitled`, `entitled_last_known [age]`, `entitled_observed` and
`not_gated [no plan signal]`. `SelectionReason` gains the additive variants
`EntitlementUnknownConfirmed`, `EntitlementOverride { reason }` and the non-account answer
`EntitlementUnsatisfied`; the proxy's `Copy` enum gains `entitlement_unknown_confirmed` and
`entitlement_override`, and the exclusions travel in an optional `selection_excluded` list of
`{account, reason}` in the capture-session answer. The two enums stay distinct and the parity
test compares the reason kind.

**Detecting and handling a plan change**

A change is detected by the first of: a token refresh (a new id token or credential), the scheduled
re-read (`reread-interval`, default 6 hours, which is also the detection bound $D$ of the
measure, and which runs for every account including an excluded one, because an account that is
never selected would otherwise never be re-read), a usage poll that names a plan, `ah credentials
verify`, or a provider denial of the agent or model. Detection is data, not a directive: the
fact changes, the state function gives a new state, and the next selection sees it.

| Event                                                        | Effect                                                                                                                                                                                                                                                                                                                                                                              |
| ------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Downgrade** (the new label lacks a need)                   | The account leaves the candidate set of that need at the next selection. Running sessions are not moved (`MAS-CON5`); `ah credentials status` shows how many still run on it. If the provider denies a running session's next request, it is re-bound by the runtime-switch path (RAR-AREQ4) among entitled alternates and the denial is recorded as `entitlement_denied_observed`. |
| **Upgrade** (the new label grants a need)                    | The account becomes a candidate at the next selection, with no directive. Its `granted` access rows are written (source `plan_entitlement`) and it counts as supply from the next plan run.                                                                                                                                                                                         |
| **Affinity or `associated_account` on a downgraded account** | The binding cannot serve, so it is not honored as a preference: the session is re-bound by the runtime-switch path with the reason shown (interactive: with confirmation). The prompt cache of an account that cannot serve is already lost.                                                                                                                                        |
| **Plan flaps** (free, plus, free inside an hour)             | Each reading is applied; hold churn is bounded by the plan's applied-change threshold (`MAS-INV11`), and an upgrade needs a label the catalog lists.                                                                                                                                                                                                                                |

**Composition with the forecast and reserve logic.** The pool $\text{Pool}(M)$ of the
[access map](#mas-access-map) and every supply figure of [Reserve planning](#mas-reserve) count only accounts
that are `entitled` (or `entitled_last_known`) for the model, and `not_gated` accounts the access map
grants the model: no plan gates a `not_gated` account, so its access entry alone decides. An account that loses a model by a
downgrade drops out of $\text{Pool}(M)$ at the next plan run and, at once, loses any hold it
carried for $M$ (`MAS-INV15`); the capacity it contributed to the scarce model is removed, the
floor is re-placed on the remaining pool, and if the remaining supply cannot meet it the planner
raises `reserve_infeasible` with the cause `supply_lost_entitlement` (so `MAS-AREQ1`'s promise is
reported, not assumed). An account that gains a model adds supply from the next plan run, after
one fresh reading (conservative: lost supply counts at once, gained supply after confirmation).
The demand history of the model is untouched: a downgrade changes supply, never the observed
demand. An `unknown` account is not counted as supply for a need that requires a known
entitlement (`unknown` access in the map keeps its own rule below).

**The access map.** The phrases above refine two statements of the map without changing the map's
data model. Source 5 (`plan_entitlement`) stays the weakest source of `access`, but a catalog
`denied` for a **fresh** label is a denial for the entitlement gate and for supply, while the map's
`unknown` remains neither an exclusion nor supply; and the rule "partial information never fails
closed" governs `access`, whereas the entitlement state of a need that requires a known entitlement
follows the fail-closed rule of this section.

**Two selection sites**

Entitlement is evaluated by the same library at both sites (`MAS-INV7`): the local launcher reads
the facts of its own registry and the account-limits store; the proxy host reads them from its
custody store and limit book, never from a device's claim (a device's observation can only narrow:
`entitled` from a device cannot add an account to a set the hard exclusions or the policy removed,
`MAS-INV10`). The proxy host applies the rule in step 4 of
[Which account a session gets](Remote-LLM-Proxy-Account-Selection.md#which-account-a-session-gets),
before the 5-hour admission and the reserve tier, using the `model` hint of the capture-session
request. Consistent with the capability advertisement of
[question 27](#data-contract-questions-for-account-limits), the host advertises the capability
`entitlement` and a device sends `entitlement_aware: true` only to a host that advertises it.
Answers: the exclusions in `selection_excluded`; for an automated opening that only unknown accounts
could serve, the existing `409 remote_proxy_admission_deferred` with `cause = entitlement_unknown`
and the next re-read as `retry_after_ms`; for an opening that nothing entitled can serve, `409
remote_proxy_entitlement_unsatisfied` with `{kind: no_entitled_account | confirm_unknown,
candidates: [{account, reason}], retry_after_ms}`, sent only to an `entitlement_aware` device. The
device runs the escalation above and, on the operator's confirmation, reopens with the account
named (step 1, never switched, answered with `selection_warning`). A host that does not advertise
the capability does not gate; `ah credentials status` says "entitlement gating not available on
this proxy host", and a device that is not `entitlement_aware` is never stranded by an unreadable label: an
interactive opening with only `unknown` candidates binds the best last-known one with a `selection_warning`, and
when a gating host has nothing but `not_entitled` accounts it receives
`409 remote_proxy_entitlement_unsatisfied` without the listing, with the explanation in its message
(`--account` is the way through). That code is not `remote_proxy_no_account`, so
`unserved-agents = "direct"` never turns it into a direct launch on the device's own login, and a
device that does not know the code fails the launch with it
([Remote-LLM-Proxy-Launch.md](Remote-LLM-Proxy-Launch.md), "What never falls back"). A named
binding (step 1) is not gated by this stage and is explained as above. An affinity or hint binding
(steps 2 and 3) whose account this stage removes is not honored as a preference (the event table
above): a hint that starts a new session leaves the opening to the next step, and the answer lists
that account in `selection_excluded` with its reason; the continuing affinity of a live session is
re-bound with reason `entitlement_lost` by the runtime-switch path (`OD-21`; interactive: with
confirmation).

**Review-bench hook**

The optional review-bench inputs ([Extension point](#mas-extension)) must not conflict with
entitlement: (1) entitlement is evaluated before any `ModelValueWeight` or `ExogenousDemand` is
read, so no value weight, score or campaign can make a `not_entitled` or `unknown` account
eligible (`MAS-INV16`); (2) the supply that a bench demand forecast is held against counts
entitled accounts only, and a campaign whose model has no entitled account is reported
`unfunded_entitlement`, not as a reserve shortfall; (3) review-bench scores and entitlement
share the canonical `model_id` of the alias table and nothing else, and a score about a model
never writes an entitlement fact.

**Invariants of the entitlement design**

| ID          | Invariant                                                                                                                                                                                                                                                                                                                                                                                   | Serves            |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------- |
| `MAS-INV16` | **Entitlement narrows, never widens.** It acts in stage 1 and only removes candidates; no score, hold, boost, bench weight or device observation makes a `not_entitled` or `unknown` (required) account a candidate. The only ways to such an account are the operator's explicit confirmation or naming.                                                                                   | AREQ6, CON3       |
| `MAS-INV17` | **Fail closed with a way through.** For a need that requires a known entitlement, an `unknown` account is never taken by an automated or scheduled launch and never picked silently (an interactive launch with no terminal may use one, with a warning and an audit event); an interactive launch is always answered (candidate, offer, or the listed exit), and `--account` always works. | AREQ6, AREQ4      |
| `MAS-INV18` | **Staleness is monotone.** The state is a pure function of fact, catalog, need and clock; age can only move `entitled` to `entitled_last_known` to `unknown`, and only a reading with a later `as_of` or an observation newer than `as_of` moves it back.                                                                                                                                   | AREQ6             |
| `MAS-INV19` | **Every exclusion is explained and minimal.** Each exclusion carries one reason of the vocabulary and the same kind at both sites; the only text-derived datum is the plan label, and no token, claim body or identifier appears anywhere.                                                                                                                                                  | AREQ6, CON1, CON2 |
| `MAS-INV20` | **Entitlement change moves no running session.** A change, by itself, binds new sessions only; a bound session is re-bound only by a provider denial, an operator action or the affinity rule above.                                                                                                                                                                                        | AREQ6, CON5       |
| `MAS-INV21` | **Supply counts only accounts that may serve the model.** Pools, floors and holds count `entitled` (and last-known) accounts and `not_gated` accounts with `granted` access; a lost model removes supply and holds at once, a gained one adds supply after a fresh reading.                                                                                                                 | AREQ6, AREQ1      |

**Operator controls**

```toml
[credentials.selection.entitlement]
mode = "enforce"            # off | advise | enforce. advise shows what would be excluded and changes nothing; default enforce (OD-22), except Codex, which stays advise until its plan structure is probed (OD-4)
max-age = "24h"             # A
grace = "48h"               # G
reread-interval = "6h"      # also the detection bound D; every account, selected or not
unknown-automated = "defer" # defer | allow (an operator may accept unknown for an agent)
catalog-overlay = "entitlements.toml"

# Escape hatch for a signal that is wrong; the assertion is itself reported as a contradiction when the
# signal disagrees. This is a plan assertion, not a never-select directive.
[credentials.accounts.codex-lab-3]
plan-override = "plus"
```

`mode` can be set per provider (`[credentials.selection.entitlement.providers.<id>]`), so a
provider whose signal is still unverified can stay in `advise` while the others `enforce`.

<a id="mas-reset-credits"></a>

#### Banked reset credits: supply and the claim action (decided by the operator 2026-11-14; mechanisms are hypotheses)

Serves: MAS-AREQ1, MAS-AREQ3, MAS-AREQ4, MAS-CON1, MAS-CON2, MAS-CON3, MAS-CON5.

_Status:_ decided by the operator on 2026-11-14 (OD-28 to OD-35); the mechanisms and numbers are hypotheses. The operator confirmed from the Codex source clone that
Codex has **banked rate-limit resets**, and asked for them to be folded into this spec as
proposed content. Nothing here is approved, no requirement text (`MAS-AREQ1`..`MAS-AREQ6`) is
changed (a measure that would need to change is listed as a
[proposed amendment](#mas-reset-amendments)), MRP12 and MRP13 of
[Model-Access-And-Reserve-Planning](../milestones/2026-11-15-Model-Access-And-Reserve-Planning.milestones.org)
plan it, and no live call has been made:
the code facts below were read from the source clone, the provider behavior they imply is
unverified until the probes (Prometheus analyses; live provider calls stay [on hold](#mas-probes)) and the operator say otherwise. Every
account, count and number in this section is an invented fixture.

This section extends, and does not replace, the older design of
[Weekly-Limit Resets and Capacity Planning](#weekly-limit-resets-and-capacity-planning-provider-gated)
(`available_resets`, `reset_expiries`, "usage-reset tokens" as arrivals in
[Reserve planning](#mas-reserve), E15). That design waited for a confirmed headless trigger
(open item S6/D6, [question 10](#data-contract-questions-for-account-limits)); for Codex the source
now shows one, so this section turns the old placeholder into two separate things that must not be
confused: a **read-only supply fact** and a **claim action**.

##### What the Codex source shows (evidence `EV34`)

Paths are under `third-party/codex/codex-rs/` at `e1b9c9457c`. Line numbers are of that revision.

| Fact                                                                                                                                                                                                                                          | Evidence                                                                                                                          |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| The usage body carries `rate_limit_reset_credits` with an `available_count` (an `i64`); the field is optional                                                                                                                                 | `backend-client/src/types.rs:23-25`, `:49`, `:62`                                                                                 |
| A separate list read returns `credits[]` (`id`, `reset_type`, `status`, `granted_at`, optional `expires_at`, `title`, `description`) and an `available_count`                                                                                 | `backend-client/src/types.rs:28-42`; `client/rate_limit_resets.rs:82-87`                                                          |
| The list read is best effort: Codex falls back to the usage body's count on an error, a parse failure or a 5 s timeout                                                                                                                        | `app-server/src/request_processors/account_processor/rate_limit_resets.rs:4`, `:10-43`; `account_processor.rs:1184-1190`, `:1218` |
| Status values `available`, `redeeming`, `redeemed` (anything else is `Unknown`); `reset_type` `codex_rate_limits`                                                                                                                             | `account_processor/rate_limit_resets.rs:136-148`                                                                                  |
| Codex lists only `available` credits, soonest expiry first, at most `available_count` of them; a credit with no `expires_at` "does not expire"                                                                                                | `tui/src/chatwidget/reset_credits.rs:17-45`                                                                                       |
| The passive reader is a distinct client method: it sends no reserve header. The opt-in method says "Opt in only for clients that can apply Reserve, not for passive account usage readers"                                                    | `client/rate_limit_resets.rs:23-32`                                                                                               |
| The header `x-openai-codex-luna-reserve: 1` is set on the **usage GET only**, never on the list or consume calls                                                                                                                              | `client/rate_limit_resets.rs:69-80`, `:82-122`                                                                                    |
| The app-server sends it only if the client declares `supports_luna_reserve`, the login is a ChatGPT login, and the account is not FedRAMP; the field's doc says it lets the backend record experiment exposure once ordinary usage is blocked | `account_processor.rs:1175-1181`; `app-server-protocol/src/protocol/v2/account.rs:310-322`                                        |
| A Codex test asserts that the reserve-capable client's usage read carries the header                                                                                                                                                          | `tui/src/app/tests/backend_banner_recovery_tests.rs:117`                                                                          |
| Claim: `POST .../rate-limit-reset-credits/consume` with `{redeem_request_id, credit_id?}` (`credit_id` omitted when absent); paths `/wham/...` (ChatGPT style) or `/api/codex/...`                                                            | `client/rate_limit_resets.rs:15-20`, `:89-122`, `:131-154`                                                                        |
| The claim answer is `code` in `reset`, `nothing_to_reset`, `no_credit`, `already_redeemed`, plus `windows_reset` (an `i64`, default 0)                                                                                                        | `backend-client/src/types.rs:105-118`                                                                                             |
| Codex's wrapper rejects an empty idempotency key or credit id, times out at 10 s (an error, outcome unknown), and requires a ChatGPT (Codex-backend) login                                                                                    | `account_processor/rate_limit_resets.rs:3`, `:49-56`, `:64-80`, `:100-119`                                                        |
| Outcome semantics in Codex's own words: `reset` "the eligible rate-limit windows were reset"; `nothing_to_reset` "No current rate-limit window is eligible"; `already_redeemed` "same idempotency key already completed"                      | `app-server-protocol/src/protocol/v2/account.rs:420-433`                                                                          |
| The Codex client generates one UUID per logical attempt, reuses it on "Try again" after an error, treats `reset` and `already_redeemed` alike as success, and shows `nothing_to_reset` as "does not need a reset"                             | `tui/src/chatwidget/usage.rs:236-237`, `:357-420`                                                                                 |
| Codex asks the human to confirm before it consumes; it never claims by itself                                                                                                                                                                 | `tui/src/app/event_dispatch.rs:1999-2013`, `:2022-2036`                                                                           |
| After a claim, Codex discards reads that started before it ("must not restore the pre-reset banner") and refreshes the limits                                                                                                                 | `tui/src/app/event_dispatch.rs:2038-2065`                                                                                         |
| The usage body also carries the backend's own decision on ordinary included usage; Codex warns that its absence is not permission to recover                                                                                                  | `backend-client/src/types.rs:47-48`; `client/rate_limit_resets.rs:39-44`                                                          |

What the **source does not show**, and the operator's note supplies (so it stays unverified until
the operator or a probe confirms it): that a claim restores **both** the 5-hour and the weekly
window (the code says only "the eligible rate-limit windows", and `windows_reset` counts them), and
that it **changes the weekly schedule** (the help-center text quoted in
[question 24](#data-contract-questions-for-account-limits) says the next weekly period starts with
the first request after the reset; that page could not be fetched). The design below assumes both,
marks them `unverified`, and degrades safely if either is false.

Two further facts about this repository bound the design. `AL-AREQ8` of
[Account-Limits-Dashboard.md](Account-Limits-Dashboard.md) makes spending resets a non-goal of the
account-limits campaign: that campaign supplies the facts, and this section owns what to do with
them. And [LLM-Request-Capture.md](LLM-Request-Capture.md) (the `chatgpt.com` listing of refused
endpoints) **refuses** rate-limit reset credits on the capture proxy, so an agent session can never
claim through the proxy's allow-list; a claim is a call that Agent Harbor's own daemon makes with
the account's credential, never traffic of a session.

##### Provider scope

| Provider              | Status in this section                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | Supply                                                                                                                                                                                                       | Claim                                                                                                              |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------ |
| Codex (ChatGPT login) | **Confirmed in code** (`EV34`); behavior of the provider unverified                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | `available_count` and the list                                                                                                                                                                               | The consume call                                                                                                   |
| Codex (API key)       | No reset credits: Codex requires a ChatGPT login for them (`account_processor/rate_limit_resets.rs:108-112`)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | 0                                                                                                                                                                                                            | Never                                                                                                              |
| Claude (full login)   | The `cedar_ember` grant program (Claude Code 2.1.322 reads it and claims through it; claims on claude.ai's usage page measured live 2026-12-10). Claimed **automatically by the cloud launcher under [CLD-AREQ17](3rd-Party-Agents/Claude-Code-Web.md#requirements-ah-cloud-cld-areq) (operator, 2026-12-10)**: only while cloud work is queued, cloud sessions can be started, the account is at its limit, and its natural reset is more than 4 hours away; every claim is logged ([Claude-Code-Web.md § Design: banked resets](3rd-Party-Agents/Claude-Code-Web.md#design-banked-resets-cld-m10-cld-m11)) | The grants of claude.ai's `usage?cedar_ember=1` (`resets_left`, `ends_at`, `usable_now`), read through the account's web session (the full login's bearer route answers none); 0 for selection (`MAS-INV26`) | `POST /api/organizations/{org}/reset_rate_limits`, the usage page's own claim, sent from the account's web session |
| Claude (setup token)  | No read: `/api/oauth/usage` needs `user:profile`, which a setup token lacks                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | 0                                                                                                                                                                                                            | Never                                                                                                              |
| Gemini                | None found: no reset-credit code in `third-party/gemini-cli` at `76e4d7c04`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | 0                                                                                                                                                                                                            | Never                                                                                                              |
| xAI, agy, others      | None found                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | 0                                                                                                                                                                                                            | Never                                                                                                              |

A provider joins only by an explicit entry in the provider table of the reset adapter, with its own
probe and operator decision (OD-35); an unknown provider has supply 0 and cannot claim, which is the
fail-closed shape of `MAS-INV4`.

<a id="mas-reset-supply"></a>

##### Banked resets as supply (read-only)

Serves: MAS-AREQ1, MAS-AREQ3. Record `E25`.

**The fact.** One logical record per `(org_id, account_id, device_id)`, stored next to the
entitlement fact (whether as columns or a sibling table is question 48):

| Field              | Meaning                                                                                                                                                                        |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `available_count`  | The provider's own count, from the usage body (always) or the list read; never inferred by Agent Harbor                                                                        |
| `credits[]`        | When the list was read: per credit a `credit_ref` (a salted hash of the opaque id, never the id in a log), `status`, `granted_at`, optional `expires_at`                       |
| `source`           | `usage_body` or `list_read`                                                                                                                                                    |
| `as_of_ms`         | When the body or the list says the count was true (the poll time of the response), never the time Agent Harbor looked at the row                                               |
| `read_at_ms`       | When Agent Harbor read it. Freshness is computed from `as_of_ms`                                                                                                               |
| `claim_generation` | The count of claims submitted for the account; a reading is valid for planning only if it was observed after the latest submitted claim ([`MAS-INV25`](#mas-reset-invariants)) |

Titles and descriptions of credits are provider text and are not kept (`MAS-CON2`).

**Staleness, consistent with the entitlement design.** The state is a pure function of the fact, the
clock and the claim generation, and age moves it only one way, as `MAS-INV18` does for plans:

| State        | Condition (age from `as_of_ms`)                                            | Counts as supply                                 |
| ------------ | -------------------------------------------------------------------------- | ------------------------------------------------ |
| `fresh`      | at most $A_r$ (default 6 hours, the entitlement re-read interval)          | Its usable credits                               |
| `last_known` | beyond $A_r$ and at most $A_r + G_r$ (default $G_r$ = 18 hours)            | Shown; counted for the forecast at 0 (see below) |
| `unknown`    | beyond $A_r + G_r$, a reading taken before the latest claim, or unreadable | 0                                                |

Equality stays in the earlier state, a future-dated `as_of_ms` is clamped to the clock, and only a
reading with a later `as_of_ms` moves the state back. The numbers are shorter than the entitlement
bounds on purpose: a credit count is spent by the operator's own use of Codex (its TUI offers the
claim) and expires, so it ages faster than a plan label. They are hypotheses for experiment `X13`
and the default of each source is the entitlement bound if `X13` finds no difference.

**Usable credits.** A credit is usable at the planned spend time $s$ if its status is `available`
and its `expires_at`, when present, is later than $s$ plus the guard (default 1 hour); when only the
count is known (no list), each credit is assumed to expire at the soonest instant the tightest
known bound permits (the conservative direction is the one that makes the credit expire early),
and with no bound known it counts 0 as supply and is only shown. The usable count is
$n_a = \min(\text{available\_count},\ |\text{usable credits}|)$; a disagreement is reported
(`credit_count_mismatch`) and the minimum is used.

**How supply is counted.** A depleted account with $n_a$ usable credits has up to $n_a$ further
restores. Each one is **expected restorable capacity**, never a certain arrival:

- _Position._ A claim at planned time $s_c$ does **not** add an arrival to the natural calendar; it
  **replaces** the account's next weekly checkpoint $r_a$ by the checkpoints $s_c$ (the restore) and
  $r'_a = s_c + \delta + W$ (the new weekly reset, $W$ = 7 days, $\delta$ the wait for the first
  request, `unverified`, question 52). The floor of [Reserve planning](#mas-reserve) therefore uses
  $\text{Arr}(t,s) = \sum_a \hat L^{lo}_a\,[\,\mathbf 1(s_c<s) + \mathbf 1(r'_a<s) - \mathbf 1(r_a<s)\,]$ for a claimed
  account, with the natural term $\mathbf 1(r_a<s)$ removed: the restore can lose a natural
  arrival, which is why [the decision rule](#mas-reset-claim) weighs it.
- _Quantity._ $\hat L^{lo}_a$ is the lower quantile (0.1) of the calibrated capacity of $M$ on the
  account, not its mean (research C4), and the weekly part is counted for the model's window only.
  If the claim answers `windows_reset` = 1 where 2 were expected, the observed ratio replaces the
  prior for that account.
- _Number of restores._ At most one per account per forecast horizon, unless the plan predicts the
  restored window to be depleted again before the next checkpoint and the minimum interval between
  claims has passed; further credits are shown, not counted.
- _Per-credit expiry._ When the list gives expiries, a credit with an expiry before the first time
  the account is predicted to need it is counted only if it can be claimed before that expiry (the
  guard of the decision rule); otherwise it is forfeit capacity, reported as `reset_credit_forfeit`.
  Count-only readings count with the assumed expiry of § Usable credits.
- _Uncertainty._ Each credit is counted at probability $\pi$ times its restore: $\pi$ = 1 when the
  account is `fresh`, the claim is reachable **without a human** (claim mode `enforce` and the account opted into
  `auto-claim`, below), and the claim at $s_c$ is executable under the claim rules (the account is
  not frozen by an unknown or failed claim, and the claim fits C5's `min-interval` per account and
  `max-per-day` per organization, the organization's claims taken in the order of their planned
  times), 0 otherwise; a `last_known` reading counts 0. This is the conservative
  rule: **the plan never relies on an action that only a human may take**. In `advise` mode (and
  when the operator has not opted the account in) the planner computes the floor twice, with supply
  0 for the holds and with the credits for the advisory line "claiming one banked reset on
  `cx-pro` would lower the floor by 210 units", so the operator sees the upside without the
  plan depending on it.
- _Read-only._ The count is a fact. Reading it spends no quota (it rides the usage poll that the
  collectors already make, or the list GET of OD-33), changes no state at the provider, and sends no
  reserve header ([`MAS-INV22`](#mas-reset-invariants)).

**Candidate or supply.** A reset-backed depleted account is **supply** in the forecast and the
reserve plan, and a **candidate** for a launch only **after a claim has completed** and the fresh
reading shows the restored windows. Until then it is excluded by the ordinary stages (the 5-hour
gate, the access map) as any depleted account is: banked supply never widens the candidate set
(`MAS-INV1`, `MAS-INV16`'s shape, [`MAS-INV26`](#mas-reset-invariants)). Entitlement still applies in
front: an account that is not entitled has no supply (`MAS-INV21`).

**`credits_only`.** A banked reset restores included quota, so it is not the `credits_only` case
of OD-2 (paid credits). A claim never makes a `credits_only` model a candidate or supply, and a
`credits_only` model is not restored by it (OD-31).

<a id="mas-reset-claim"></a>

##### Claiming a reset (an active reserve action)

Serves: MAS-AREQ1, MAS-AREQ3, MAS-AREQ4. Records `E26`, `E27`.

**The action.** `claim(account, credit_ref?)` sends `POST consume {redeem_request_id, credit_id?}`.
It is irreversible, it consumes a forfeitable credit, it restores the 5-hour and the weekly window
(unverified), and it changes the weekly schedule, so it perturbs every future reset time of the
account. It is therefore a reserve **decision**, taken in the same plan run as holds, gated by the
same mode ladder, and never a side effect of a read.

**Actors.** Exactly three, and only the first two may submit a claim:

| Actor           | May claim when                                                                                                                                                | Audited as       |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------- |
| `operator`      | The operator confirmed it by name (`ah credentials resets claim ACCOUNT`, or the WebUI confirmation of a proposal), in any mode; the same hand as `--account` | `actor=operator` |
| `planner-owner` | `claim` is `enforce`, the account has `auto-claim = true`, and this site is the account's claim owner                                                         | `actor=planner`  |
| anything else   | Never: a passive reader, a collector, a session, a review-bench campaign, a device that is not the claim owner, a hint from a device                          | not possible     |

The claim owner of an account is the planner owner of [Placement](#mas-placement) (OD-18: the hub, else the named `planner-owner` of a deployment without a hub; never elected). An account used from two sites (a device and
a proxy host that both hold its credential, gap G1) still has one claim owner; the other site only
**proposes** (its proposal is delivered as an advisory to the owner) and never calls consume. An
empty owner means no planner claim at all (the fail-closed shape).

**Decision rule.** The planner proposes a claim for account $a$ at time $s$ only if **all** of these
hold, evaluated in this order; the first failure is the recorded `skip_reason` and nothing is
sent:

| Gate | Condition                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | `skip_reason`                                           |
| ---- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------- |
| C0   | Provider has an adapter, the login is a ChatGPT login, the account is entitled for the need (`MAS-INV21`), the claim is enabled for the actor and the mode (below), no claim is open for the account                                                                                                                                                                                                                                                                                                                                            | `not_eligible`                                          |
| C1   | The supply fact is `fresh`, and a **claim-time read** made after the decision (at most 60 s old, usage plus list) still shows a usable credit and the same `claim_generation`                                                                                                                                                                                                                                                                                                                                                                   | `stale_count`, `no_credit`                              |
| C2   | The account is _binding_: it is blocked now (the backend's ordinary-usage decision is `false`, or the used share is at the limit, `types.rs:47-48`) or predicted blocked inside the lead time, **and** it is what limits the fleet (a mandatory demand for a model that only it serves, or the pool floor is infeasible without it, or an operator-set overdue target, or the account is past its credit-adjusted depletion target, the overdue state of `MAS-AREQ7`)                                                                           | `not_blocked`, `not_binding`                            |
| C3   | Not wasted. Net usable gain $\Delta$ over the horizon is positive and the value $V$ of the automatic claim policy is at least $\theta$ (OD-34: default 0.25, raised by the stopping rule while later windows remain, 0.10 at the expiry deadline; this subsumes a fixed benefit share and a fixed distance from the natural reset, since on OpenAI a late claim fails the value test), and the 5-hour window alone is not the blocker when waiting it out is within the wait-out bound (a 5-hour block self-heals; the claim is for the weekly) | `near_natural_reset`, `low_benefit`, `wait_out_cheaper` |
| C4   | Not perturbing a better-timed reset. The **what-if plan** (the planner recomputed with the claim applied: checkpoints $s_c$ and $r'_a$ in place of $r_a$, horizon and overdue state re-derived) does not lower the reachability of any scarce model and does not push another account's checkpoint into a gap; ties keep the natural calendar                                                                                                                                                                                                   | `perturbs_better_reset`                                 |
| C5   | Rate limits: at most one claim per account per `min-interval` (default 24 hours) and at most `max-per-day` per organization (default 2); an unknown outcome freezes the account (below)                                                                                                                                                                                                                                                                                                                                                         | `rate_limited`, `account_frozen`                        |
| C6   | The expiry rule: a credit that would expire before the account's natural need may be claimed earlier than C2 allows only if C3 and C4 still hold (use-it-or-lose-it never overrides "wasted" or "perturbing"); the latest safe claim is the expiry minus 2 hours (OD-34), where OpenAI claims only if $V \ge 0.10$ and otherwise forfeits and reports                                                                                                                                                                                           | (relaxes C2 only)                                       |

$\Delta$ is the usable capacity gained, net of the natural arrival that the new schedule displaces:
$\Delta = \min\big(D_a,\ (\hat L_a - c_a(s)) + \hat L_a[\mathbf 1(r'_a \le s{+}H) - \mathbf 1(r_a \le s{+}H)]\big)$
with $D_a$ the forecast demand the account can serve in the horizon $H$. It can be **negative**: a
claim a day before a natural reset gives back less than the reset would have delivered. A negative
or small $\Delta$ is still allowed when the claim buys **access** that nothing else provides (an
`MAS-AREQ1` reachability gain), because `MAS-CON3` ranks model access above depletion speed; the cost
is recorded and reported (worked scenario W22 of the test strategy).

A claim never replaces, reorders or bypasses a stage of selection. After a completed claim the
account re-enters through the ordinary stages (entitlement, admission, reserve, score), and the
5-hour gate sees the restored window only from a fresh reading (`MAS-INV1`, `MAS-INV2`).
`MAS-AREQ4` is unchanged: no interactive launch waits for a claim. When every candidate is blocked
and a claim is available, the interactive launch is answered as usual, and the claim is a listed
**offer** ("use a banked reset on `cx-pro`, 2 available, expires in 3 days"), never a precondition,
and never taken silently.

**Modes.** A separate switch (`off`, `advise`, `enforce`; OD-32). It is the one switch the operator's enforce-at-once choice (OD-16) does not cover, because a claim is irreversible: the default is `advise` until the supervised first claim per provider has been recorded (below), then `enforce` per account with `auto-claim`, which defaults to true for Codex ChatGPT logins (OD-29):

- `off`: the count may be read (read mode) but nothing is proposed and no planner claim is made.
- `advise` (**dry run**): the full decision is computed, including the what-if plan, and recorded as
  `would_claim` or `skip` with its reason and expected $\Delta$; it is shown in status and the WebUI
  and an operator can confirm it. Nothing is sent by the planner.
- `enforce`: planner claims are made only for accounts with `auto-claim = true`; every other account
  stays `advise`. Per-provider.

**Automatic claim policy (operator, 2026-11-14, OD-28, OD-29, OD-32, OD-34, OD-35; every number below is a hypothesis for `X13`, and the shift semantics are unverified).**
The operator wants banked resets used automatically, and observes that the providers differ: on OpenAI the 7-day window is
reset to end 7 days after the reset, on Anthropic the windows stay the same, so using a reset late in the week makes little sense
on either (Anthropic: the restored quota may not be burnable before the unchanged boundary; OpenAI: the imminent natural reset
has value that a claim throws away), and credits must be used before they expire.

- _First claim supervised._ The first claim per provider is made or confirmed by the operator by name, and its readings before
  and after are recorded; this resolves the schedule shift (questions 24 and 52). Until then the policy assumes `shift_later`.
- _Value of a claim_ (weekly quota = 1, $d$ days into the window, $u$ the used share, $b$ the burn per day, $\delta$ the delay
  before the clock restarts). OpenAI: $V_O = u - (d+\delta)/7$: it falls by 1/7 per day for a depleted account and is best
  at the moment the weekly limit is hit. Anthropic: $\text{gain}_A = \max(0, \min(1, B) - \min(1-u, B))$ with $B = b(7-d)$:
  never negative, small only when the account cannot burn the restored quota before the boundary.
- _Which moment._ Claim at the weekly depletion iff $V \ge \max(0.25, W_{k-1})$, with $W_{k-1}$ the expected value of waiting for
  the next of the $k$ windows left before expiry (optimal stopping on the observed depletion days; a first backtest on two weekly
  cycles of Claude data gives the thresholds day $\le$ 3.9, 2.6 and 1.9 with 2, 3 and 4 windows left, about +70% value per
  credit over claiming at every first depletion).
- _Before expiry._ The latest safe claim is the credit's expiry minus 2 hours. There, OpenAI claims only if $V \ge 0.10$, otherwise
  the credit is forfeited and reported (`reset_credit_forfeit`); Anthropic always claims, since a claim is never harmful.
- _Consume more while a credit exists._ The operator's strategy: while an account holds a usable credit, its depletion target of
  `MAS-AREQ7` is pulled earlier, $N_{\text{eff}} = \min\big(N,\ 7(1-\theta_k),\ \text{days to expiry} - \text{guard} - 1/b\big)$, and its overdue
  boost is steeper ($\tau/2$), so the credit is claimed at its best time. Admission still dominates ([E28](#mas-register)); the
  pull applies only when the account can reach depletion before the credit expires (the last 48 hours of its own burn).
- _Providers._ Codex ChatGPT logins: automatic, by this planner. Claude full logins: automatic, by the cloud launcher and not by
  this planner, under the operator's rule of 2026-12-10 ([CLD-AREQ17](3rd-Party-Agents/Claude-Code-Web.md#requirements-ah-cloud-cld-areq)):
  a claim is made only while cloud work is queued, cloud sessions can be started, the account is at its limit and its natural
  reset is more than 4 hours away, and accounts whose grants expire soonest are drained first. The claim follows this section's
  execution rules (the request id persisted before the send, one open claim per account, an unknown outcome freezing the account)
  and its audit events; its state machine is `ah_credentials::claude_reset_claim`. Gemini, xAI, agy and others: none (OD-35).
- _Failure modes to test:_ the shift semantics differ from the assumption; Codex limit collectors are blind (their series
  stopped on 2026-11-03), so reachability cannot be computed; several accounts depleting together hit the 2-per-day cap
  (claim in order of the smallest $d$); the operator spends a credit by hand in the Codex TUI while the planner is about to claim;
  a retry after a lost response spends a second credit (question 54); the model assumes demand always exceeds quota.

`ah credentials resets claim ACCOUNT --dry-run` prints the same decision for one account in any mode
and sends nothing; without `--dry-run` it is the operator actor and always works for a Codex ChatGPT
account (it asks for confirmation unless `--yes`).

**Execution and failure handling.** A claim is a small state machine persisted in the store, one row
per account, a unique constraint on the open row:

`proposed` → `authorized` (operator confirmation or `auto-claim`) → `submitted` (the
`redeem_request_id`, a fresh UUID, is **persisted before** the request is sent) → one of
`reset`, `nothing_to_reset`, `no_credit`, `already_redeemed`, `unknown` → `reconciled`.

| Result                                  | Handling                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| --------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `reset`                                 | Success. Re-derive the calendar ([below](#mas-reset-calendar)); record `windows_reset`; re-read the list.                                                                                                                                                                                                                                                                                                                                                                           |
| `already_redeemed`                      | Success of an earlier attempt with the same id (as Codex treats it, `usage.rs:370`); do not claim again; re-derive as `reset`.                                                                                                                                                                                                                                                                                                                                                      |
| `nothing_to_reset`                      | Nothing consumed as far as the code states; the gate C2/C3 was wrong; record `claim_wasted_avoided`, re-read, back off the account for the minimum interval.                                                                                                                                                                                                                                                                                                                        |
| `no_credit`                             | The count was stale; set the fact to count 0, re-read the list, mark the credit gone (a `credit_id` claim: that credit only).                                                                                                                                                                                                                                                                                                                                                       |
| Timeout, 5xx, transport error (unknown) | The credit may or may not have been spent. **Retry with the same `redeem_request_id`** after a backoff, at most 3 times in 15 minutes (the id makes a retry safe: a completed claim answers `already_redeemed`). Never mint a new id for the same logical claim. If still unknown, **reconcile by reading** (the count fell and the used share dropped means it was spent), and if that is ambiguous freeze the account for claims (`account_frozen`) until the operator clears it. |
| 4xx other                               | Failed; do not retry; record and freeze the planner path for the account until the next scheduled read shows a change.                                                                                                                                                                                                                                                                                                                                                              |

Reads that started before the claim was submitted are **inert** for the account afterwards (Codex
does the same, `event_dispatch.rs:2038-2065`), so a late pre-claim reading cannot revive the old
picture. The `redeem_request_id` is not a credential, but it is not logged in full either (a prefix
and the `credit_ref` hash appear in audit).

**Audit.** One event per transition: `reset_claim_proposed`, `_skipped` (with the `skip_reason`),
`_would_claim` (advise), `_authorized` (actor), `_submitted`, `_outcome` (code, `windows_reset`),
`_unknown`, `_reconciled`, `_frozen`, `_cleared`. Fields: account id, provider, actor, mode, gate
results, the supply fact's `as_of_ms` and state, $\Delta$, the checkpoint set before and after,
`redeem_request_id` prefix. No token, claim body, cookie or provider text appears.

<a id="mas-reset-calendar"></a>

**Schedule perturbation: what the planner re-derives after a claim.** A completed or unknown claim
is an **own-caused off-schedule reset event** of one account:

1. The account's weekly checkpoint $r_a$ is dropped and the account contributes no weekly checkpoint
   (the conservative rule for "no reliable reset time") until a reading taken **after the first
   request that follows the claim** shows the new `reset_at` ($r'_a$, `unverified`); a 5-hour
   window is also re-read.
2. The depletion deadline anchors to the claim time ([E15](#mas-register) anchoring), the horizon is
   recomputed, the overdue state is cleared, and the pace averages restart for the account.
3. The event is labeled `own_claim` so mass-reset detection (two or more accounts, half the
   provider's, ten minutes) does not count it and no announced-reset rule fires.
4. The gate's closed row for the account is cleared as for a window reset, and the next admission
   uses only a post-claim reading (`MAS-INV13`'s gate state is not carried across).
5. The plan epoch advances for every model whose pool contains the account (`MAS-INV14`), and the
   holds are recomputed once.
6. The remaining credits are re-read: the count, the next expiry and the next-claim time are updated.

An unknown outcome applies steps 1 and 5 at once (the checkpoint is withdrawn while the truth is
unknown) and the rest on reconciliation.

<a id="mas-reset-header"></a>

##### The reserve header: passive readers never send it

The header `x-openai-codex-luna-reserve: 1` belongs to **Codex's Luna Reserve**, a provider feature
(an automatic fallback once ordinary usage is blocked, with the backend recording experiment
exposure, `account.rs:310-322`; Codex modules `luna_reserve_*`, `tui/src/backend_banners.rs:11-12`).
It is **not** the reserve plan of this section; the two meet only in the rule of who may send it, and
the spec names them apart: _Luna Reserve_ is the provider's, _reserve plan_ and _hold_ are ours.

- A **passive reader** (every collector of the account-limits campaign, the usage poll, the list
  read, the status refresh, a probe) never sends the header and never calls consume
  ([`MAS-INV22`](#mas-reset-invariants)). Reading banked resets works without it: Codex's own passive
  method returns the credits with no header (`rate_limit_resets.rs:23-26`).
- The **active** path, the claim path (and any later path that applies Luna Reserve), is the only
  one that _may_ send it, and only on a **usage read** (never on consume), only for a ChatGPT
  non-FedRAMP login (the condition Codex applies, `account_processor.rs:1175-1178`), and only if the
  operator enabled it (`send-luna-reserve`, default `false`, OD-30). Agent Harbor does not apply a
  reserve model fallback today, so it is not "a client that will apply the reserve"; the
  recommended default is therefore **never send it**, even on the claim path, until the operator
  decides that Agent Harbor applies Luna Reserve (open, question 53).
- **Decision (operator, 2026-11-14, OD-30).** This spec keeps the earlier note's ceiling (nothing but the active claim path may ever send the header), and the claim path does not send it by default, because Agent Harbor applies no Luna Reserve fallback and sending it would record an experiment exposure for a feature it does not use. The operator wants the fallback itself to be a separate user setting that the proxy applies: the proxy strips the header from Codex requests until every OpenAI account is really exhausted and passes it back only if the user's configuration asks for it, and that configuration is consulted when Codex launches. That is request rewriting at the proxy, outside the selection design, recorded as [RLP-AREQ8](Remote-LLM-Proxy.md#rlp-areq8-luna-fallback-is-a-user-setting-the-proxy-applies-only-at-exhaustion) and the issue `2026-11-14-the-proxy-passes-codex-s-luna-reserve-header-before-every-account-is-exhausted`. `send-luna-reserve` stays the claim path's own switch, default `false`.
- Because the field makes the backend record an experiment exposure, sending it from a passive reader
  would change provider-side state of an account by being read; this is the reason for an invariant
  and not a style rule.

<a id="mas-reset-invariants"></a>

##### Invariants for banked resets (proposed)

Continuing the numbering of the [design invariants](#mas-invariants) and of the entitlement ones
(`MAS-INV16`..`MAS-INV21`). A grep of `specs/`, `milestones/` and `docs/` found no earlier
`MAS-INV22`..`MAS-INV27` or `E25`..`E27` of this family. Tests: `SEL-P-S25`..`SEL-P-S30`,
`SEL-P-L21` of the [test strategy](Account-Selection-Test-Strategy.md#sel-reset-credits).

| ID          | Invariant                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | Serves             |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------ |
| `MAS-INV22` | **Passive reads never reserve and never claim.** No read path (collector, usage poll, list read, status, probe) sends `x-openai-codex-luna-reserve` or calls consume; only the active claim path may send the header (on a usage read, when enabled) and only a claim may call consume.                                                                                                                                                                                             | CON2, AREQ4        |
| `MAS-INV23` | **A claim is gated by mode and actor.** No planner or automated path claims in `off` or `advise`, or in `enforce` for an account without `auto-claim`, or from a site that is not the claim owner; a retry of an already submitted claim with its persisted id is not a new claim and may finish after a mode change; an operator claim is its own actor, audited, and never a mode. Interactive launches never wait for a claim.                                                   | AREQ4, CON3        |
| `MAS-INV24` | **One owner, one open claim, one id.** At most one claim is open per account; the `redeem_request_id` is persisted before the request is sent and reused on every retry of that logical claim; an unknown outcome blocks any new id for the account until reconciled or cleared; the credits consumed never exceed the claims deliberately authorized.                                                                                                                              | AREQ1, AREQ3       |
| `MAS-INV25` | **A claim re-derives the calendar.** After a completed or unknown claim, the account's weekly checkpoint is withdrawn, the deadline anchors to the claim, the overdue state and gate row are cleared, the epoch advances, and no reading observed before the submission is used; the event is `own_claim` and never counts as a mass reset.                                                                                                                                         | AREQ1, AREQ3, CON1 |
| `MAS-INV26` | **Banked supply is a conservative read-only fact.** Supply is at most the minimum of the count and the usable credits, counts only when `fresh` and only when the claim is reachable without a human, has its own `as_of_ms` and monotone staleness, never makes an account a candidate before a completed claim, and is 0 for a provider with no adapter.                                                                                                                          | AREQ1, CON2        |
| `MAS-INV27` | **No wasted and no perturbing claim.** Every planner-submitted claim passed the decision rule (an operator-named claim is exempt from C2 to C4 but is audited, and `--dry-run` shows the same verdict) against a claim-time read: positive net usable gain or a reachability gain, not within $\tau_{near}$ of the natural reset, and a what-if plan that does not lower reachability; every skip carries a reason; the advise decision equals the enforce decision minus the call. | AREQ1, AREQ3, CON3 |

`MAS-INV4` (fail open on missing information) is refined, for claims only, by the reverse direction:
a missing, stale or unparsable input to a claim makes the planner **not claim** (the neutral value of
an irreversible action is inaction), and never blocks a launch.

<a id="mas-reset-amendments"></a>

##### Proposed amendments to requirement measures (pending operator)

No requirement text is edited. If the operator approves banked resets as supply, these measure
changes are proposed and listed here for decision (OD-28, OD-29):

- `MAS-AREQ1`, measure: "at least one account can serve the model at every instant" should state
  that an account with only banked resets serves at an instant only after a completed claim, and
  that the probability $q$ is evaluated with supply counted by the conservative rule of
  [Banked resets as supply](#mas-reset-supply).
- `MAS-AREQ3`, measure: "the best achievable (the offline optimum ...)" must say whether the offline
  optimum may spend banked credits. Proposed: the optimum may spend them at the cost and timing
  rules of the claim (otherwise the comparison charges the planner for credits it declined to spend
  on purpose), and a credit that expired unused while a positive-gain claim existed is reported as
  waste (`FM-21`).
- `MAS-AREQ4`, observation: no change of measure; a claim is never a precondition of a launch.

##### Operator controls

```toml
[credentials.reset-credits]
read = "off"               # off | passive: read the count (and, after OD-33, the list); Codex ChatGPT logins only
claim = "advise"           # off | advise | enforce: planner-initiated claims; advise until the supervised first claim is recorded, then enforce (OD-32); the operator's own claim always works
claim-owner = ""           # defaults to planner-owner; empty means no planner claim
fresh = "6h"               # A_r
last-known = "18h"         # G_r
min-value = 0.25           # theta of the value rule (OD-34); 0.10 at the expiry deadline
expiry-guard = "2h"
min-interval = "24h"       # between claims on one account
max-per-day = 2            # per organization
send-luna-reserve = false  # only the claim path may send it, only on a usage read

[credentials.accounts.codex-lab-1]
auto-claim = true          # the default for Codex ChatGPT logins (OD-29); false opts one account out
```

`ah credentials resets` lists, per Codex account, the banked resets with their expiries and as-of
time; `ah credentials resets claim ACCOUNT [--credit REF] [--dry-run] [--yes]` is the operator
actor; `ah credentials status` and the WebUI show "N banked resets (next expires in 3 d, as of 20
min ago)" and, in `advise`, the proposed claim with its reason. These surfaces are a **proposed
extension** of [Account-Limits-Dashboard.md](Account-Limits-Dashboard.md) and the account-limits
campaign owns the display.

##### Relation to defect D2 and probe P4

D2 ([research findings](#mas-research)) is that the AL8 parsers never read
`rate_limit_reset_credits`. Supply needs that read first: fixing D2 for this field (capture of
`available_count`, and later the list, with `as_of_ms`) is a prerequisite of everything above, and
D2's issue file is not changed here. Probe P4 ([probes](#mas-probes)) reads the count and, once OD-33 allows, the list
(ids hashed, status and expiry only) from Prometheus, through the exporter series it adds, not from the provider. **No
probe ever calls consume**, and none sends the reserve header. How a claim changes the schedule can
only be learned from a claim the operator makes by hand (recorded passively, question 52), never
from a probe.

_Cross-reference (account-limits milestones AL27 and CLD-M10):_ the read of D2's reset-credit part
is implemented in [Account-Limits-Dashboard.md § Banked resets](Account-Limits-Dashboard.md#banked-resets):
per account, `available_count` with its `as_of_ms` (`observed_at_ms`) and source, from the usage
body only (no list read, OD-33; no reserve header, `MAS-INV22`), served as `reset_credits` on
REST. It also reads Claude's `juniper_tide` and `cedar_ember` members (mapping unconfirmed,
`confirmed: false`), with every grant's expiry and the soonest expiry stored as the banked-expiry
row, and records that `anthropic-ratelimit-unified-representative-claim` names the binding window,
not a grant. No read path claims. Claude's claim, `POST /api/organizations/{orgId}/reset_rate_limits`,
is sent only by the cloud launcher's claim under CLD-AREQ17 (the Claude row of [Provider scope](#mas-reset-credits)).
The selection snapshot still counts banked supply as 0 (`MAS-INV26` is this spec's to apply).

##### Design element records (`E25`..`E27`)

- **E25 — Banked supply as a conservative read-only fact** ([supply](#mas-reset-supply)).
  _Serves_ AREQ1, AREQ3. _Hypothesis_: counting expected restorable capacity at the lower quantile,
  only when fresh and only when reachable without a human, improves reachability without ever
  relying on an unspent credit. _Validation_: SEL-T-442, SEL-T-443, SEL-T-444, SEL-T-457, X13.
  _Threshold_: supply never exceeds $\min(\text{count}, \text{usable})$; zero candidate-set widening;
  staleness boundaries exact. _Fallback_: supply 0 (read-only display).
- **E26 — Claim decision rule** ([claim](#mas-reset-claim)). _Serves_ AREQ1, AREQ3, CON3.
  _Hypothesis_: gating on binding, not-wasted and not-perturbing against a what-if plan avoids
  wasted and harmful claims while keeping access. _Validation_: SEL-T-445, SEL-T-446, SEL-T-451,
  SEL-T-453, SEL-T-455, SEL-T-456, X13. _Threshold_: `FM-19` (wasted-claim share) at most 5%,
  zero perturbing claims, `FM-21` (forfeit while a positive claim existed) at most 5%.
  _Fallback_: `advise` only.
- **E27 — Claim execution: owner, idempotency, failure** ([execution](#mas-reset-claim)).
  _Serves_ AREQ1, AREQ4. _Hypothesis_: a persisted id, one owner and read-based reconciliation make
  a claim safe against timeouts and two sites. _Validation_: SEL-T-447, SEL-T-448, SEL-T-449,
  SEL-T-450, SEL-T-452, SEL-T-454, SEL-T-458. _Threshold_: `FM-20` (credits consumed beyond those
  authorized) is 0 under every interleaving. _Fallback_: the operator actor only.
- **Passive/active separation** is invariant `MAS-INV22`, tested by SEL-T-440 and mutation `MUT-69`,
  and has no fallback: it is a safety property.

**Experiment `X13`** (banked resets; same rules as [Experiments](#mas-experiments)): _Question_: which
thresholds ($A_r$, $G_r$, $\tau_{near}$, min benefit, min interval) keep wasted and perturbing claims
at zero while few credits are forfeited? _Alternatives_: the grid of the control block; supply
counted at the mean, at the 0.1 quantile, or at 0; claim only on demand against claim ahead of
expiry. _Metric and go/no-go_: `FM-19` at most 5%, `FM-20` = 0, `FM-21` at most 5%, and reachability
at least the no-supply baseline. Until recorded claims exist the schedule shift is a simulator
parameter (`shift_later`, `shift_none`, `shift_earlier`), and a result is valid only if it holds
under all three.

<a id="mas-forecast"></a>

#### Per-model demand forecast

Serves: MAS-AREQ1.

**Inputs** (metadata only, no prompt, response or repository content is read or stored):

- **Session history**: per session, `(model_id, account_id, started/ended, request count, input
and output token counts, origin)` where `origin` is `interactive`, `scheduled:<campaign>` or
  `automated`. This is the demand signal. A session with several models contributes to each.
- **Account limits capture**: AL2 limit headers and AL8 usage bodies, stored in
  `account_limit_observations`. They give the _supply side_ and the conversion between units:
  `used_percent`, `used`, `limit_value`, `unit`, `reset_at_ms`, `window_seconds`, per `scope`.
- **Proxy-observed model field** of each served request (the `model` value only), which fills in
  attribution where session history has no model.

**Capacity units.** The planner works in one demand unit per model, $u_M$: requests when the
provider counts requests, otherwise tokens weighted by a fixed per-provider input/output ratio from
the catalog (an inexact ratio widens $\sigma_L$ below instead of failing). An account's capacity
for $M$ is $c_a = \min_w\, \text{remaining}_w \cdot \hat L_w$ over the windows $w$ that bind $M$:
its per-model window when it has one, and the account-wide windows of 24 hours or more (the
5-hour rolling window stays with `five_hour_risk` and the wait-out rule; it limits the rate, not
the stock). $\text{remaining}_w$ is the window's unused share (the `Window inputs` rule above) and
$\hat L_w$ its limit in $u_M$: `limit_value` when counts are reported, otherwise
$\Delta u / (\Delta \text{used\_percent}/100)$ estimated by a robust (Theil-Sen) regression of the
account's served units against its `used_percent` movement over at least 5 increments, with the
fit's spread kept as $\sigma_L$ (added to $\sigma_b$ for that account). `used_percent` also moves
for usage outside Agent Harbor (the provider's own apps, another org). That residual is a
background drain the hold cannot stop, so its recent quantile rate enters the safety margin $m$
([Concurrency](#mas-placement)), and intervals where it dominates are dropped from the
calibration. No calibration means "capacity unknown", and the model has no plan.

<a id="mas-plan-cost"></a>

**Plan cost and the dollar capacity $K$** (operator decision, 2026-11-04).
The same calibration, with API-equivalent dollars as the unit, prices subscription traffic in
money. It serves the session cost of
[LLM-Request-Capture.md § LRC-AREQ2](LLM-Request-Capture.md#lrc-areq2), the cost segment of the
[session viewer status bar](Session-Viewer-Status-Bar.md#svsb-areq6) and the plan-worth listing of
[Account-Limits-Dashboard.md § AL-AREQ12](Account-Limits-Dashboard.md#al-areq12). It deliberately
goes beyond [Platform-Analytics.md](../platform/specs/Platform-Analytics.md), which stops at the
API-equivalent cost and makes no capacity assumption; that spec's position holds for the platform's
analytics, and this estimate is labelled as one wherever it is shown.

- **$K$.** $K_w(a, c, m)$ is the API-equivalent USD (list prices of
  `crates/ah-llm-cost/data/price-table.toml`) that one full window $w$ (`rolling_5h`, `weekly`)
  of account $a$ holds for model class $c$ in speed mode $m$.
- **Prior.** Before any measurement $K$ comes from the versioned prior table
  `crates/ah-llm-cost/data/plan-capacity-priors.toml`: per `(provider, plan, model class, window)`
  it gives $K^{lo}, K^{med}, K^{hi}$ (5th, 50th, 95th percentile), the cache and model mix the
  sources measured, the basis (reported or inferred), the confidence, the sample size, the date the
  row took effect and its sources. A plan rename or limit change is a new dated row, never an
  edit. A class without a row derives its prior from the table's `[weights]`. The prior is
  log-normal: $\mu_0 = \ln K^{med}$, $\sigma_0 = (\ln K^{hi} - \ln K^{lo}) / (2 \cdot 1.645)$. The
  row's cache mix is rescaled to the account's own: every percentile of the prior's $K$ is
  multiplied by the ratio of the account's API-equivalent dollars per unit of the window meter at
  the account's mix to that at the row's mix, the dollars from the same price table and the meter
  units from the meter's fitted weight per token kind. The row's mix is its numeric `cache_share`,
  the share of the input its sources measured that was read from the cache ("Mix rescale" below).
- **Measurement.** The account's served API-equivalent dollars per request
  ([LRC-AREQ1](LLM-Request-Capture.md#lrc-areq1)), weighted by model class and mode, regressed by
  Theil-Sen against the window's `used_percent` movement as for $\hat L_w$ above, gives
  $\hat K_w$ and its spread; on the log scale $\sigma_m = \text{spread} / \hat K_w$. Intervals
  dominated by background drain are dropped, as above.
- **Update.** The estimate is the precision-weighted combination
  $\mu = (\mu_0/\sigma_0^2 + \ln \hat K_w/\sigma_m^2) / (1/\sigma_0^2 + 1/\sigma_m^2)$, with
  $\sigma^{-2} = \sigma_0^{-2} + \sigma_m^{-2}$, so it moves from the prior to the measurement as
  increments accrue (no measurement: the prior; fewer than 5 increments: no measurement term). Its
  state is `prior` (no measurement term), `measured` (the prior's weight
  $\sigma^2/\sigma_0^2$ below 10%) or `blended`, and its interval is
  $e^{\mu \pm 1.645\sigma}$. A measurement outside the current estimate's 99% interval for 24 hours
  of increments restarts the measurement from the change, and the step is recorded (a provider
  changing a plan's limits).
- **Plan cost of a request.**
  $\text{plan cost} = \text{API-equivalent} / K_w \times P_w$, where $P_w$ is the account's plan
  price per window: `plan_price_usd_month`
  ([Account-Limits-Dashboard.md § Plan worth](Account-Limits-Dashboard.md#al-areq12)) divided by
  the windows of kind $w$ in a month (`weekly`: 4.35). $w$ is the weekly window when the account
  has one, else its longest window with an estimate. An account with no estimate (no prior row and
  no measurement) or no plan price has no plan cost; an API-key account's plan cost is its
  API-equivalent cost.
- **Real cost of a subscription request** (operator decision, 2026-11-23). A request served on a
  subscription plan has as its real cost the plan cost above, from its account's estimate for the
  request's model class and speed mode (the series of the plan-worth listing,
  [Account-Limits-Dashboard.md § AL-AREQ12](Account-Limits-Dashboard.md#al-areq12)). It is an
  estimate and is shown as one: the status row writes the real figure `≈$`
  ([Session-Viewer-Status-Bar.md § Segments](Session-Viewer-Status-Bar.md#segments)), the cost
  popup states each estimate's state (`assumed` for the prior alone, `blended`, `measured`) and
  its interval ([§ Cost popup](Session-Viewer-Status-Bar.md#cost-popup)), and the usage summary
  counts the request in its `planEstimate` basis
  ([LLM-Request-Capture.md § LRC-AREQ2](LLM-Request-Capture.md#lrc-areq2)). The figure's interval
  is the plan cost at the two ends of $K$'s 90% interval. A subscription request whose series has
  no estimate (an account with no priced plan, or a class or mode the listing has no row for) has
  no real cost, and the real figure uses its API-equivalent cost in its place, marked `~$`. A
  Claude plan's fast-mode request is such a request until its series has window observations: the
  priors give Anthropic no speed multiplier, and no evidence says how fast mode draws on a Claude
  plan's window, so its plan cost is not guessed from the standard prior. `~$` therefore stays for
  accounts with no priced plan and for the classes and modes of a priced plan that have neither a
  prior nor observations.

  **As implemented (M6, 2026-11-15; M6b, 2026-11-24).** The estimate is
  `ah_account_limits::plan_cost` (pure: readings and served usage in, estimate out) and the
  priors load in `ah_llm_cost::plan_priors`. The section left these decisions open; M6 and M6b
  make them:
  - _Series._ A series is one account's model class in one speed mode. A plan has a series for
    each row in force (standard mode); for each class whose `[weights]` entry gives its value per
    limit as another class's (`value_per_limit_as`), with that class's row (`sonnet-5.5` takes
    the Opus row: Claude Sonnet has the Opus row's prior); and, where the provider's `[weights]`
    give a speed multiplier and the price table prices none of the provider's models in fast
    mode, for the fast mode of each, at the standard prior over the multiplier (a fast request
    costs the same API-equivalent and uses `fast` times the window: ChatGPT plans, 2.5;
    `ah_llm_cost::plan_priors::prior_series`). A class whose entry is a `limit_per_token` needs
    the price ratio of two models the class names do not fix and has no prior series. Anthropic
    has no speed multiplier, so a Claude plan's fast mode has a series only once it has window
    observations. A served request's class is its model's family (`opus`, `sonnet`, `sol`,
    `gemini-pro`, `grok-build`; `ah_llm_cost::plan_worth::model_class`) and its mode `fast` when
    its usage reports the fast speed.
  - _Fit._ An increment is the span between two consecutive readings of one window
    with the same reset, and its served usage is the dollars completed in `(start,
end]`. The regression is Theil-Sen through the origin: $\beta$ is the median of
    the increments' $\Delta u / D$ (percentage points per API-equivalent dollar) and
    $K = 100/\beta$. Without an intercept, drain cannot hide in one.
  - _Class and mode weighting._ An increment calibrates a series only when that
    (class, mode) series is the window's sole served traffic in it. An increment with
    two series is excluded and counted as `mixed`. A served request whose model is in no
    described class (a Claude Sonnet, say) is still window traffic: it is the class `other`,
    so an increment it shares with a described class is `mixed`, not drain.
    `[weights]` derives a prior for a class without a row; it does not weight the measurement.
  - _Background drain._ The drain rate is the median $\Delta u / \Delta t$ over
    increments with no served traffic (at least 3 are needed). An increment of the fit
    with no movement is not dropped: it is joined to the increments after it until the
    reading moves, so each increment the fit reads spans a movement of the reading and
    the dollars served since the last one (a span a reset ends with no movement is left
    out and counted). An increment whose drain is at least half its movement is excluded
    and counted; the rest have the drain subtracted before the fit.
  - _Spread._ The spread is the standard error of the median: $1.2533\,\sigma_\beta /
    \sqrt{n}$ with $\sigma_\beta$ the IQR divided by 1.349, in USD. The log-scale
    $\sigma_m$ is the spread divided by $\hat K$, floored at 0.01 so that identical
    increments do not claim certainty.
  - _Steps._ A step is a full day of usable increments whose $\hat K$ differs from
    that of the segment before by more than $z_{99}$ times the combined log-scale spread
    of the two estimates. The segment restarts at the step, and the step is recorded
    with both levels. (The segment's band alone flagged noise on a constant $K$.)
  - _Prior-only interval._ $e^{\mu \pm 1.645 \sigma_0}$ with $\sigma_0$ from the logs of
    the 5th and 95th percentiles. It is symmetric in log space about the median, so it
    equals (low, high) only when the percentiles are log-symmetric.
  - _Month._ A month is 30.45 days: weekly is 4.35 windows, a 5-hour window 146.16.
  - _Mix rescale: the meter's weight per token kind, fitted from fleet data (operator decisions,
    2026-11-23 and 2026-11-29; milestone M6c)._ The price table prices each token kind but says
    nothing of its weight on the window meter, so each kind's weight relative to uncached input is
    estimated from the fleet's own data, and the prior is rescaled with it. Asked whether each
    account has a capacity scale of its own, the operator answered on 2026-11-29: "I can't rule out
    that the providers are treating individual accounts differently. We should have all hypotheses
    in place until we have evidence to rule them out." That answer governs the fit: every hypothesis
    below is fitted and kept open, none is assumed, and no weights are recorded until a reviewed
    change names the hypothesis the evidence supports, with the numbers.
  - _Mix rescale, served tokens._ The remote proxy counts each served request's tokens per account,
    plan and kind in `ah_llm_proxy_account_tokens_total{agent,account,plan,direction}`
    (`direction`: `input`, `output`, `cache_read`, `cache_creation`; `plan`: the priced plan the
    account's recorded plan tier maps to by the table below, or `unmapped`), once per request from
    its usage record ([Remote-LLM-Proxy.md § Metrics](Remote-LLM-Proxy.md#metrics)). The
    per-account series let the hypotheses with a scale or weights per account be fitted, the `plan`
    label those that share them by plan.
  - _Mix rescale, the model._ A pool is one provider's window kind. Each increment $i$ (two readings
    of one window instance an hour apart) of account $a$ satisfies
    $\Delta u_i = s_{g(i)} \sum_k w_{h(i),k} T_{ik} + d_a \Delta t_i + \varepsilon_i$: $\Delta u_i$ is
    the movement of `account_window_utilization_ratio` in percentage points as read, $T_{ik}$ the
    increase of the account's counter of kind $k$, $\Delta t_i$ the increment's hours,
    $w_{\cdot,input} = 1$, $s$ a capacity scale, $w$ the weights and $d_a$ the account's background
    drain (movement the proxy did not serve). An account here is one account on one plan; a plan
    change starts a new one. An account whose plan is `unmapped` is a group of its own wherever a
    hypothesis groups by plan.
  - _Mix rescale, the hypotheses._ Each hypothesis is one grouping of the scales $s_g$ and the
    weights $w_h$. All are fitted to every pool, and each is ruled out only by the comparison below
    (its BIC more than 10 above the lowest):
    - _H1:_ a scale per account; the provider's accounts share the weights. The data rule it out
      when the accounts weigh the kinds differently (as under H3 or H3c) or their capacity changes
      from day to day (H4), since one set of weights and one scale per account then leave
      residuals the other hypotheses remove.
    - _H2:_ a scale per plan, which the plan's accounts share; the provider's accounts share the
      weights. It is H1 with fewer scales, and the data rule it out when accounts on one plan have
      different capacities. With each plan held by one account it is the same model as H1, and the
      two cannot be told apart.
    - _H3:_ a scale and weights per account. The data rule it out when its extra weights do not
      lower the residuals by enough to pay for them, as when the accounts share the weights.
    - _H3c:_ a scale per account; the accounts of one plan (a provider cohort: the plan is the only
      cohort the counter labels) share weights. It sits between H1 and H3, and is ruled out as H3
      is, or when the accounts of one plan weigh the kinds differently.
    - _H4:_ a scale per account and UTC day (a day with fewer than 5 served increments joins the
      account's day group before it); the provider's accounts share the weights. It is the
      time-varying capacity that the _Steps_ of the estimate above allow for a plan's limits:
      without it a capacity that drifts while an account's mix drifts would be read as weights. The
      data rule it out when the capacity is constant, since its day scales then do not pay for
      themselves.
  - _Mix rescale, the fit._ Least squares by Levenberg-Marquardt with Marquardt's diagonal scaling,
    from equal weights, the scales and drains solved exactly for each step's weights (variable
    projection: they enter the model linearly). A fit has converged when the residuals are within
    $10^{-6}$ of orthogonal to every column of the Jacobian, when a step taken with damping of at
    most 1 lowers the squared residuals by less than $10^{-12}$ of them, or when no parameter moves
    by more than $10^{-10}$ of itself. A fit that has not converged in 200 iterations is refused as
    _did not converge_. Only a converged fit has its separation measured: the smallest singular
    value of the Jacobian's columns of the free weights and the drains, each scaled to unit length,
    with the scale columns projected out. A converged fit whose separation is under 0.005 is refused
    as _not separable_, and one that puts a weight below 0 is refused. On the synthetic fleets of
    the fit's tests (six accounts, three weeks of hours), one mix for every account gives 0, and
    0.0015 with counting noise of 1%; accounts whose mixes differ but never vary give 0 under H1 and
    0.014 under a scale their plan shares (H2); hourly mixes that vary by tens of percent per kind
    give 0.03 under H3 and 0.07 to 0.12 under the others. No fleet data has been measured yet.
  - _Mix rescale, whole-percent readings._ No increment is dropped on its movement, and the drain is
    a parameter of the fit, not a median subtracted first. Providers report utilization in whole
    percent, so most hours of a lightly used account read no movement ("still"); dropping those, or
    the increments a drain dominates, selects on the outcome and biases the fit. A reading quantized
    to $q$ percentage points is the true utilization plus a rounding error within $\pm q/2$, so an
    increment's movement carries the difference of two such errors: its mean is 0 once a window has
    moved more than a few quanta (the utilization's fractional part is then spread over the
    quantum), and it telescopes over consecutive increments, so least squares over every increment
    is unbiased there and the quantization adds only noise (variance $q^2/6$, consecutive
    increments' errors correlated by $-\tfrac12$ through their shared reading, which the BIC and
    the bootstrap treat as independent). A window starts at 0, so its first quanta lack that
    spread: the error of its first increments depends on their movement. A weekly window moves
    through many quanta and is barely affected; a 5-hour window of a lightly used account, which
    moves only a few quanta in all, is. In the M6c review's simulation (per-account least squares,
    floored readings, windows restarting at 0 every 5 hours) the weights were off by up to about a
    third at 0.5 percentage points per served hour and within a tenth from 2; weekly windows and
    windows that never restart stayed within about a tenth at 0.5 and a few percent from 2. The
    fit's own tests cover only windows that never restart. A
    reviewed change that records a 5-hour pool's weights states the pool's movement per window.
    The report states whether a pool's readings were whole percent. _Background drain_ above,
    which joins increments with no movement and drops those a drain dominates, is the rule of the
    measurement of $K$, not of this fit.
  - _Mix rescale, minimum data._ A pool is fitted only with at least 2 accounts that each have at
    least 5 served increments (an account with fewer is left out and counted), at least 30 served
    increments in all, and uncached input served; otherwise it is refused as a whole, and none of
    the hypotheses is fitted. A hypothesis one of whose weight groups was never served uncached input
    is not fitted. A kind a weight group was never served has no weight in it.
  - _Mix rescale, spread._ A weight's spread is the half-width of its 90% bootstrap interval: 1.645
    times the standard deviation of the weight over 200 refits from a fixed seed, each on the
    increments resampled with replacement within each scale group of each account (the account,
    and under H4 its day group), each starting from the fit. A refit that does not converge, or
    whose separation is under 0.005, is a failed refit: it is counted and left out of the spread,
    and a hypothesis with more than one failed refit in ten has its weights refused as _unstable_.
    An unstable hypothesis is still compared, since its fit on the whole pool converged and was
    separable.
  - _Mix rescale, comparison and verdict._ The primary criterion is the Bayesian information
    criterion, $\text{BIC} = n \ln(\text{RSS}/n) + k \ln n$ over the pool's $n$ increments, $k$ the
    hypothesis' free parameters (scales, weights other than input's, drains). A hypothesis whose BIC
    exceeds the lowest by more than 10 is rejected: a Bayes factor above about 150, "very strong"
    evidence on Kass and Raftery's scale (_JASA_ 90, 1995). It is chosen over the held-out error
    because the hypotheses are nested least-squares models that differ in how many parameters they
    spend: the BIC is consistent among them (with enough data it selects the true one), so it
    rejects a hypothesis that fits only by spending parameters the data do not need, H3 on a fleet
    that shares its weights, which the held-out error cannot, since a hypothesis that contains the
    true one predicts held-out increments about as well. The held-out error guards the BIC's
    Gaussian assumption: every fifth increment of each account, in time order, is held out, each
    hypothesis is fitted again on the rest, and the paired difference of the squared held-out errors
    against the hypothesis with the lowest BIC is taken in standard errors. The verdict is
    _supported_ for that hypothesis only when every hypothesis was compared, every other one is
    rejected, it has a held-out error, and no other's held-out error is lower by more than 2.326
    standard errors (one-sided 99%). Otherwise the verdict is _cannot distinguish_, naming the
    hypotheses not rejected and those not compared, and why. A hypothesis with no converged,
    separable fit is not compared and is not ruled out, so it prevents a verdict of supported.
  - _Mix rescale, where the fit runs._ Offline. Today it reads the fleet's Prometheus as the probes
    do (§ Probes for the manager), an optional store under § Architecture's no-Prometheus rule; the
    same fixture is to be built from hub or proxy records once they hold the mix (the issue named
    under "until the first fit"): `scripts/ews-proxy-series-fixture.py export` and `sanitize` turn the
    series into an anonymized recorded-series fixture (keeping `plan`, a closed set of plan ids), and
    `cargo run -p ah-credentials --features test-support --example meter_weights -- <fixture>`
    fits every hypothesis to each pool and prints each fit (its weights with their spread, its
    separation, residual, BIC, held-out error and bootstrap refits) or why it has none, each
    hypothesis' standing under the rule above, and the verdict. Only when the verdict supports a
    hypothesis under which the provider's accounts share the weights (H1, H2, H4) does it print a
    draft `[[meter_weights]]` entry. It records nothing. Its increments are taken an hour apart
    (`ah_credentials::meter_fit`), each carrying the plan whose counters moved in it; one across a
    reset, one over which a counter fell (a proxy restart), one longer than four hours and one in
    which two plans' counters moved (a plan change) are dropped and counted. The fit is
    `ah_account_limits::meter_weights`.
  - _Mix rescale, versioning._ Weights are recorded only by a reviewed change to
    `plan-capacity-priors.toml` that names the hypothesis the evidence supports, with the numbers.
    Each `[[meter_weights]]` entry, one per provider and window, states `effective_from`,
    `hypothesis` (H1, H2 or H4), `evidence` (the comparison the report printed: each hypothesis' BIC
    above the lowest and held-out error or why it was not fitted, and the verdict), `fitted_from` (the fixture and its
    time range), the accounts and increments behind the fit, and each kind's weight and spread. The
    loader refuses an entry with no hypothesis, with one under which the weights differ between the
    provider's accounts (H3, H3c: one entry per provider cannot state them, and no rescale by
    account or plan is specified), or with no evidence, so no weights reach the rescale without a
    recorded hypothesis. An entry is never edited, like a prior row: a new fit is a new entry with a
    later `effective_from`, and the rescale uses the entry in force on its day.
  - _Mix rescale, the rescale._ The factor of an account's series is $(D/W)_{account} / (D/W)_{row}$
    over the account's served requests of that series: $D$ is their API-equivalent dollars at their
    own rates, $W$ their meter units under the weights in force, and the row's mix is the same
    requests with `cache_share` of their input read from the cache, the rest of the input split
    between uncached input and cache writes as each request split it, and the output unchanged. No
    factor is computed, and the prior is used as written, when no weights are in force for the
    plan's provider and window, the row has no `cache_share`, the account was served no request of
    the series, or a request holds a kind the weights give no value for. A row in the `prior` state
    whose prior was not rescaled is labelled `unrescaled` in the listing, the CLI and the cost
    popup; a rescaled one is not (`ah_llm_cost::mix_rescale`,
    `ah_rest_server::account_limits::plan_worth`).
  - _Mix rescale, until the first fit._ The priors file records no weights. Real weights need
    several days of the per-request mix with its `plan`, on accounts whose mixes vary. Under the
    no-Prometheus rule (§ Architecture) that history must come from what the hub and the proxy
    record; today only the fleet's Prometheus holds it (the counter with its `plan` label, 15-day
    retention), a gap recorded in
    `issues/2026-12-05-the-plan-worth-mix-fit-has-no-source-but-prometheus.org`. They also need a report whose verdict supports one
    hypothesis under which the provider's accounts share the weights. That report's entry, recorded by a reviewed change, is
    the first. Until then every prior is used unrescaled, and every `prior`-state row is
    `unrescaled`. Should the evidence support H3 or H3c, recording weights first needs a spec change
    that specifies a rescale by account or by plan.

**Claude plan rows (approved by the operator, relayed by the manager, 2026-11-15), and plan tiers
mapped by evidence (operator decision, 2026-11-23).** An account's recorded plan tier, read under
its limit provider, picks its prior rows. A bare `max` with no other evidence is priced as Claude
Max. A new `plan_tier` label is mapped without asking when the provider's own plan page or API
names the plan unambiguously; the mapping is added here with its source and is `assumed` until the
operator confirms it. An assumed mapping, and the bare `max`, is marked `assumed tier` on every
surface that shows the figure (the CLI, the REST field `assumed_tier` and the cost popup), so a
reader knows it is inferred. Labels not listed are unpriced, and those accounts have no plan cost.
The table is `ah_llm_cost::plan_priors::PLAN_MAPPINGS`; confirming a mapping moves it to
`confirmed` there and here.

| Limit provider   | `plan_tier`                                  | Prior rows        | Status    | Source                                                                                                                                                                                                                                            |
| ---------------- | -------------------------------------------- | ----------------- | --------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `anthropic`      | `pro`                                        | `claude-pro`      | confirmed | operator, 2026-11-15                                                                                                                                                                                                                              |
| `anthropic`      | `max_5x`, `default_claude_max_5x`            | `claude-max`      | confirmed | operator, 2026-11-15                                                                                                                                                                                                                              |
| `anthropic`      | `max_20x`, `default_claude_max_20x`, `ultra` | `claude-ultra`    | confirmed | operator, 2026-11-15                                                                                                                                                                                                                              |
| `anthropic`      | `max`                                        | `claude-max`      | assumed   | operator, 2026-11-15: a bare `max` spans both Max plans and is priced as Claude Max by default                                                                                                                                                    |
| `openai-chatgpt` | `plus`                                       | `chatgpt-plus`    | assumed   | OpenAI's Codex client, not the plan page or the API: the usage API's `plan_type` `plus` is shown as "Plus" by [`codex-rs/tui/src/subscription.rs`](https://github.com/openai/codex/blob/f69c660a83/codex-rs/tui/src/subscription.rs) (2026-11-05) |
| `openai-chatgpt` | `prolite`                                    | `chatgpt-pro-100` | assumed   | as above: "Pro 100"                                                                                                                                                                                                                               |
| `openai-chatgpt` | `pro`                                        | `chatgpt-pro-200` | assumed   | as above: "Pro 200"                                                                                                                                                                                                                               |
| `openai-chatgpt` | `promax`                                     | `chatgpt-pro-500` | assumed   | as above: "Pro 500"                                                                                                                                                                                                                               |

The ChatGPT rows rest on weaker evidence than the rule asks for: the usage API answers with a
bare `plan_type`, and the plan each value stands for is the name OpenAI's own Codex client
displays for it, not a statement of OpenAI's plan page or of the API. They are priced as `assumed`
and need the operator's confirmation like every assumed row; until then every surface marks them
`assumed tier`.

No Gemini Code Assist tier is mapped: `loadCodeAssist` names the tier by an id (`standard-tier`,
`g1-pro-tier`, ...) that neither Google's quota page nor Gemini CLI ties to a Google AI plan, so the
Google AI Pro and Ultra rows price no account until such evidence is found.

The prior table's main rows (`version = "2026-11-27.1"`; weekly windows, median and 90% range,
API-equivalent USD; month = week × 4.35; the file has the 5-hour rows, mixes, notes and sources):

| Plan (price/month)                                     | Weekly $K$ (lo / med / hi) | Month (med) | Basis, confidence              | Main sources                                                                                                                                                     |
| ------------------------------------------------------ | -------------------------- | ----------- | ------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Pro ($20)                                       | 125 / 155 / 271            | ~675        | reported, medium-high (n = 79) | [wokey](https://wokey.ai/claude-usage-limits), [SemiAnalysis](https://explainx.ai/blog/semianalysis-claude-vs-chatgpt-subscription-api-value-limit-testing-2026) |
| Claude Max ($100; formerly Max 5x)                     | 520 / 775 / 1,316          | ~3,370      | inferred, low-medium           | [Botfarm](https://botfarm.run/blog/claude-max-true-price/), SemiAnalysis                                                                                         |
| Claude Ultra ($200; formerly Max 20x, from 2026-10-30) | 1,100 / 1,550 / 2,700      | ~6,700      | reported, medium-high (n = 18) | wokey, SemiAnalysis, Botfarm                                                                                                                                     |
| ChatGPT Plus ($20), Codex                              | 49 / 60 / 66               | ~260        | inferred, low-medium           | [inventivehq](https://inventivehq.com/blog/codex-subscription-usage-measured)                                                                                    |
| ChatGPT Pro ($100), Codex                              | 243 / 350 / 380            | ~1,500      | reported, medium (n = 1)       | inventivehq, SemiAnalysis                                                                                                                                        |
| ChatGPT Pro ($200), Codex                              | 480 / 650 / 670            | ~2,800      | reported, medium (n = 1)       | inventivehq, SemiAnalysis                                                                                                                                        |
| Google AI Pro ($20)                                    | 130 / 200 / 400            | ~870        | inferred, low                  | [Code Assist quotas](https://developers.google.com/gemini-code-assist/resources/quotas)                                                                          |
| SuperGrok ($30)                                        | 70 / 90 / 110              | ~390        | inferred, very low             | [tracecheck](https://tracecheck.dev/grok-build/usage-limits/)                                                                                                    |

Each range includes the roughly 20% spread between accounts on the same plan. API credits bundled
with a plan that the coding agent cannot spend (Anthropic's monthly Platform credits on Max and
Ultra) are not counted.

**Shared windows.** Models that share one window $w$ share its capacity. A hold is in its own
model's unit, so the holds on that account add as shares of the window: $\sum_M h_{a,M} / \hat
L_{w,M}$, each model's hold divided by the window's limit in that model's unit. When the sum
exceeds $\text{remaining}_w$ the holds are scaled down in proportion to $v_M$ until it does not,
and `reserve_infeasible` is raised for the models cut. Raw holds of different models are never
added to each other or compared with one model's $c_a$.

**Estimator.** Hourly buckets $d_M(h)$ per model, 168 hour-of-week bins $b(h)$:

1. _Clean._ Winsorize each bucket at the p99 of the model's pooled hourly series of the last 8
   weeks (a per-bin p99 would be the maximum of at most a dozen samples and clip nothing), so a
   one-off burst cannot inflate the level, and remove `scheduled:*` sessions from the baseline;
   they re-enter as known future demand ([Extension point](#mas-extension)).
2. _Level and shape._ Multiplicative seasonality in the Holt-Winters form: the shape $s_M(b)$ is
   the per-bin weekly factor, weighted across weeks with half-life 3 weeks, normalized to mean 1
   over the week, and shrunk toward 1 with $s = (n\,\hat s + \kappa)/(n + \kappa)$, $\kappa = 2$
   weeks, $n$ the weeks seen. Level $\ell_M$ is the exponentially weighted mean of the last 7 days
   of cleaned demand divided by that shape (half-life 2 days), so seasonality is not counted
   twice. The point forecast is $\hat d_M(h) = \ell_M\, s_M(b(h))$ and
   $\hat D_M(t_0, t_1) = \sum_h \hat d_M(h)$ over the interval.
3. _Quantile._ Cumulative demand over an interval of $n$ days is lognormal and mean-preserving:
   $\sigma^2(n) = \sigma_d^2/n + \sigma_b^2$ ($n$ in days, at least 1/24),
   $Q_q = \hat D \exp(z_q \sigma - \sigma^2/2)$. $\sigma_d$ (daily noise) and $\sigma_b$ (bias)
   default to 0.6 and 0.25 and are **replaced by backtest values**: each planner run scores the
   forecasts of the last 8 weeks against the demand that followed, from daily origins and for
   horizons of 1, 2, 3, 5 and 7 days (many overlapping origins, so a weekly window still gets a
   usable fit), fits $\sigma$ to the realized log-ratios, and shrinks it toward the defaults when
   fewer than 20 origins exist; coverage is reported (Observability). The lognormal form assumes
   demand that is positive most hours. A model with more than half of its hourly buckets at zero
   (intermittent demand) uses an empirical quantile of whole-day block resamples of the last 8
   weeks instead, scaled by the level ratio, so that a rare heavy day is not averaged away.
4. _Horizon._ Each query names its own interval: from now to a checkpoint of the model's pool
   ([Reserve planning](#mas-reserve)), never a fixed span. A 5-hour window gives an hours-long
   interval and a weekly window a days-long one, from the same hourly series.

**Cold start and confidence.** `confidence` is $\min(1, \text{weeks of history}/4)$ times the
share of the last 7 days with data. With 3 to 28 days of history the shape is flat ($s \equiv 1$)
and $\sigma_d = 0.9$. With less than 3 days the level is the pool's observed consumption rate of
the last 24 hours attributed to $M$, with the same $\sigma_d$. With no data there is no forecast.
A plan below `min-confidence` (default 0.3) is advisory ([Operator controls](#mas-controls)). A
forecast of zero protects nothing: a model the operator needs but that has no history is protected
only by an explicit `min-hold` or `pin-hold` ([Operator controls](#mas-controls)).

**Retention.** Hourly buckets for 90 days, then dropped; no per-request rows are kept for the
planner. The stored row is `(org_id, model_id, class_id, hour_ms, units, requests, origin)`: a count,
never content, keyed by model and policy class and not by account, so a viewer of a model's forecast
learns nothing about one account. `class_id` is the opaque id of the requesting session's policy
class ([Policy classes](#mas-placement)): each class's floor is forecast from its own rows, and a
model's forecast is the sum over its classes. Calibration of $\hat L$ reads the per-account served units from the session history
and the limit store, not from these buckets.

<a id="mas-reserve"></a>

#### Reserve planning

Serves: MAS-AREQ1, MAS-AREQ3.

**Floor.** For a scarce $M$ at time $t$, let the _checkpoints_ be the reset instants $r_a > t$ of
the accounts of $\text{Pool}(M)$ (plus a banked reset when its trigger is confirmed, at its
expected spend time). $\text{Arr}(t,s)$ is the capacity that arrives strictly before $s$ from the
resets in $(t, s)$: $\sum_{a:\,r_a<s} \hat L_a$ (the full window of $M$ on that account). An
account whose window _rolls_ instead of resetting at an instant contributes no checkpoint; it
returns capacity continuously, $(s-t)\,\hat L_a/W_a$ for a window of length $W_a$, to
$\text{Arr}(t,s)$. An account with no reliable reset time contributes neither (its capacity is
counted as in hand only), which is the conservative direction. The **pool floor** is

$$F_M(t) = \max\left(0,\ \max_{s \in \text{checkpoints}} \left[\,Q_q(t,s) - \text{Arr}(t,s)\,\right]\right),$$

where $Q_q$ is the quantile forecast of the _mandatory_ demand for $M$, the part that cannot move to
another model: $\theta_M$ times the historical forecast of [Forecast](#mas-forecast) ($\theta_M$ observed from
sessions that kept $M$ after a switch was possible; default 1) plus the planned work of
[Mandatory demand](#mas-surplus); $Q_q$ below means this mandatory quantile $Q^{\text{man}}_M$.
The floor is the demand that must be served by quota already in hand: for the first checkpoint, all of its demand; for a later one, its demand minus
what earlier resets bring. Because $Q_q(t,s)$ is the cumulative demand up to $s$, which only grows
with the instant, covering the endpoint covers every earlier instant. After the last reset of
the pool everything is restored and the floor is 0. The floor needs the plan to be re-run at each
reset (an event trigger, [Placement](#mas-placement)): $\text{Arr}$ assumes the fresh window is
still intact when it arrives, and the post-reset hold is what keeps it so.

_Probability._ The model is cut off if _any_ checkpoint's demand exceeds the hold, and
`MAS-AREQ1` asks for no such instant in the whole window with probability $q$. The quantile $Q_q$
of the floor is therefore taken at the level $q_K = 1 - (1-q)/K$ for the $K$ checkpoints of the
window, so that by the union bound every checkpoint is covered at once with probability at least
$q$. The demands at later checkpoints contain the earlier ones, so the events are strongly nested
and the real joint figure lies near $q_K$; the simulation measures it
([Verification strategy](#mas-verification)), and the claim of `MAS-AREQ1` is the joint one.

**Where the floor is held.** The floor is a pool-level quantity, placed on accounts by filling in
order of _latest reset first_ (ties: least-substitutable first, meaning the account whose loss
shrinks $\text{Pool}(M)$ most; then lowest score). Quota left unspent at a reset is forfeited, so
the quota worth holding is the one that is forfeited last: holding on the latest-reset account
leaves the earlier-resetting accounts free to be depleted before their resets, whereas a hold on
an early-resetting account would idle quota that expires soonest. $h_a(t)$ is the amount placed
on $a$ ($0 \le h_a \le c_a$). A hold on an account that resets at $r_a$ counts toward a checkpoint
$s > r_a$ only up to $Q_q(t, r_a)$, the demand that can actually arrive before it expires, so the
filling spills to the next account instead of counting idle quota twice. If the filling cannot
fund some checkpoint, or the total would exceed `max-hold-fraction` of $\sum_a c_a$, the hold is
capped, the shortfall is recorded, and the plan carries `reserve_infeasible`, which is shown and
audited ([Observability](#mas-integration)); selection still follows rules 1 to 4 on the capped
hold.

**Draw-down stop schedule.** Traffic is split in two:

- _M-pinned_ traffic (the session needs $M$) may draw the whole of $c_a$;
- _other_ traffic (it does not need $M$, or can use another model) may draw $a$ only while
  $c_a - x \ge h_a(t)$.

The stop is therefore a path, not a constant. $F_M(t)$ is recomputed every planner run, and it falls
as the window closes, because $Q_q(t,s)$ shrinks with the remaining interval. The _cover_ of a
holder is $N_a(t) = h_a(t)/\lambda_q(t)$ days, where $\lambda_q$ is the quantile demand rate: how
many days of quantile demand its hold serves. Other traffic stops drawing $a$ at the instant
$c_a(t) \le h_a(t)$. A holder with a surplus therefore spends the surplus first and then stays at
the hold while the hold shrinks, so the stop falls in the last days before the checkpoint as the
remaining demand shrinks with it. At the last checkpoint the hold is 0 and the remainder is free for
the depletion goal. The hold is continuous in time except where a checkpoint passes (the floor
then re-targets the next checkpoint, as in the worked example); the planner applies a hold change
only when it differs from the applied one by more than 5% of $c_a$, so the 10-minute cadence does
not make routing flap.

**Release rules**, each recomputed on the next run or immediately on the event:

- the checkpoint passes (a window reset): the hold on that account is dropped and recomputed;
- the forecast drops (lower $Q_q$ or higher confidence): the floor falls;
- another pool account gains capacity (a reset spent, a plan upgrade): the floor falls;
- the operator releases it (`ah credentials reserve --release`);
- the account becomes unusable (`!= Active`, expired): the hold moves to the next account in the
  placement order, and the pool is re-evaluated.

**Conflict with the depletion goal.** Reserve holding dominates only on accounts of $\text{Pool}(M)$
for a scarce $M$, and only up to $\min(c_a, F_M)$. Everything above the floor is _surplus_ and is
depleted as before. The floor reaches 0 at the pool's last checkpoint, so end-of-window depletion is
preserved: the planner changes _when_ quota is spent, not whether it is.
The depletion goal is sharpened by the target horizon of [Depletion horizon and pace](#mas-horizon), which applies to this discretionary quota only.
For routing, `weekly_pressure` (and `new_window_bonus`, which stays as is) is computed for
non-pinned slots on the **discretionary view**, $(c_a - h_a)/\hat L_a$ in place of the remaining
fraction, so a holder looks as depleted to the pressure term as it is for those slots. Reserve and
pressure do not count the same quota twice: the hold is subtracted once, in this view, and rule 2
below acts only on the account whose discretionary quota cannot cover the slot's draw. $M$-pinned
sessions use the full view and are never penalized by a hold, so they keep spending the
earliest-expiring quota of the pool first (the ordinary `Auto` preference) and the hold is the last
quota they touch.

**Usage-reset tokens.** A banked reset on a pool account counts as an arrival at its expected
spend time, once its headless trigger is confirmed (open item S6/D6 of
[Credential-Automation.md](Credential-Automation.md)); until then it counts for 0. _Refinement decided by the operator, 2026-11-14 (OD-28):_ for Codex the supply rule, the checkpoint replacement (a claim replaces the natural weekly checkpoint instead of adding an arrival) and the claim gate are in [Banked reset credits](#mas-reset-credits). Concentrate-to-
unlock may drive a holder below its hold only when the floor recomputed with the spend as an
arrival is 0.

**Objective.** The hold minimizes the expected cost
$J(F) = c_u v_M\, E[(D - F)^+] + c_w \rho\, E[(F - D)^+]$: unmet demand, weighted by the model's
value $v_M$, against held quota that is never used, weighted by the share $\rho$ of it that cannot
be recovered (1 when the holder's window closes with the hold unspent; less when the holder keeps
the quota into a new window, because it is then merely delayed). The minimizer is the newsvendor
quantile, so the $q$ of the floor is not a free constant:

$$q^\* = \frac{c_u v_M}{c_u v_M + c_w \rho}.$$

Defaults: $c_u / c_w = 9$ gives $q^\* = 0.9$ for $v_M = 1$, $\rho = 1$; $v_M = 3$ gives
$27/28 \approx 0.964$; a holder that keeps its quota past the checkpoint ($\rho = 0.2$) gives
$9/(9+0.2) \approx 0.978$. `quantile` in configuration overrides the derived value, and
$q = q^\*$ is capped at 0.99 because the estimator cannot support tails beyond that. $\rho$ depends
on the placement, which depends on the floor; the planner breaks the circle by using the previous
run's placement (the first run uses $\rho = 1$).

**Worked example** (units: `orion-max` requests; the model is reachable only through `agy:a1` and
`agy:a2`, so it is scarce):

- $a_1$: 300 left, resets in 5 days, window 400. $a_2$: 120 left, resets in 2 days, window 400.
- Level: $q = 0.9$ and $K = 2$ checkpoints, so $q_K = 0.95$ ($z = 1.645$).
- Estimator: $\hat D(0,2\text{d}) = 126$, $\sigma = \sqrt{0.36/2+0.0625} = 0.49$, so
  $Q_{0.95} = 126\, e^{1.645(0.49) - 0.12} \approx 251$; likewise $Q_{0.95}(0,5\text{d}) \approx 537$
  and $Q_{0.95}(2\text{d},5\text{d}) \approx 347$.
- Checkpoints: $s = 2$ d ($a_2$ resets): $\text{Arr} = 0$, so $251$. $s = 5$ d ($a_1$ resets):
  $\text{Arr} = 400$ (the fresh $a_2$ window), so $537 - 400 = 137$. $F = \max(251, 137) = 251$.
- Placement, latest reset first: $h_{a_1} = 251$, $h_{a_2} = 0$. Surplus is
  $(300 + 120) - 251 = 169$: $a_2$ is drawn to 0 by other traffic (its quota is lost at day 2
  otherwise), and $a_1$ gives up 49.
- Without the plan, other traffic can leave both accounts empty on day 1 and `orion-max` is
  unavailable until day 2. With it, the probability of a shortfall anywhere in the window is at
  most $1 - q = 10\%$, and the held 251 on $a_1$ is not wasted: $a_1$ is not at its checkpoint, so $\rho$ is small and the
  unused part stays available.
- On day 1 the floor is $Q_{0.95}(1\text{d},2\text{d}) = 63\,e^{1.645(0.65)-0.211} \approx 149$ (the
  later checkpoint gives $444 - 400 = 44$), and the hold on $a_1$ falls with it. At day 2, $a_2$
  has reset (its next reset is day 9, a 7-day window), so it now resets last; the floor
  $\max(347,\ 726 - 400) \approx 347$ to $a_1$'s checkpoint is placed on $a_2$ (400 in hand),
  and $a_1$ is free to be depleted.

<a id="mas-burn"></a>

#### Session burn and total estimator

Serves: MAS-AREQ2 (admission needs the rate at which a session will spend), MAS-AREQ3 and
MAS-AREQ1 (campaign and scheduled demand).

_Hypothesis_ (to be validated, [register E7/E8](#mas-register)): two questions asked of every
candidate session can be answered upfront, from the description of its task, by a model so small
that time and space are negligible, and the first answer is good enough to gate on.

1. **Burn rate** $b$ (units per hour): how fast the session will spend the account. It depends
   mostly on the project and the workload (a session that waits on a long test suite burns
   slowly), so it is expected to be predictable.
2. **Total** $S$ (units): how much it will spend in all. It depends on how complex the task turns
   out to be, so it is expected to be weakly predictable per session. It is therefore always
   predicted as a distribution, used as an upper quantile, updated as the session runs, and
   trusted mostly in aggregate over a campaign.

Units are the capacity units of [Per-model demand forecast](#mas-forecast). A burn or a total
reaches each gate in the unit of the window that gate tests: the 5-hour window's for
[Five-hour admission](#mas-admission), the weekly row's for
[Weekly-window admission](#mas-weekly-admission). A value in capacity units (rungs 1 to 3, a live
session's observed rate, a `burn_hint`) is converted by that window's calibration from served units
to its unit, per `(account, model class, mode)` ([C4](#mas-research)). A window with no such
calibration, such as a percent-only window read in points, takes the rung-4 default computed over
that window, which is in its unit, and never an unconverted value.

**Interface.** The estimator sits behind a trait so the model can change without touching the
callers; the rest of this section is one implementation of it.

```text
trait SessionDemandEstimator {
    fn predict(&self, launch: &LaunchDescriptor) -> SessionForecast;   // total: never panics, no I/O
    fn refine(&self, f: &SessionForecast, p: &SessionProgress) -> SessionForecast;
    fn observe(&mut self, label: &SessionLabel);                        // online update at session end
    fn calibration(&self) -> CalibrationReport;                         // coverage, pinball loss, n, level
}
SessionForecast { burn_p50, burn_p90, total_p50, total_p90, level: Option<Level>, n_train }
```

`level` says which rung of the ladder below produced the answer; `None` means "no estimate" and
the consumer falls back (admission by the concurrency cap).

**Implementation under test (hashed linear quantile model).**

- _Features_ $x$ (sparse, signed): hashed unigrams and adjacent bigrams of the task or campaign
  description (lowercase, split on non-alphanumerics, tokens of 2 to 24 characters, at most 256
  distinct tokens), hashed with an organization-keyed hash into $D = 2^{15}$ buckets
  ([feature hashing](https://arxiv.org/abs/0902.2206)); one-hot agent, `model_id`, opaque
  project-class id, origin, campaign id and a 4-way time-of-week class; $\ln(1+\text{length})$.
  The description is the text the operator typed for the task or campaign, never repository
  content or conversation. It is hashed on the machine that holds it; **only the predicted
  numbers leave that machine** (the `burn_hint` of [Placement](#mas-placement)), and the stored
  training row keeps the hashed bucket counts, not words. This is a deliberate, bounded widening
  of "metadata only" and is listed for the reviewer to challenge
  ([Open design choices](#mas-challenges)). With `features = "project"` only the categorical
  features are used.
- _Amended 2026-11-14 (OD-6)._ The operator allows description words as estimator features with no hashing requirement, and
  embeddings or language models may read them, any model subject to configuration: "I consider this an open research problem and
  I don't want to impose any restrictions yet." The rules below were the recommended defaults. Rules 1 (off unless
  `features = "description"`, default `project`), 4 (only numbers go to a proxy host; label rows only to the planner owner of the
  same organization) and 5 (rows deleted after 90 days) stay. Rules 2 and 3 describe the default hashed form; a configured form
  that stores or sends text, or an embedding, replaces them, and text leaves the organization only when the operator configures an
  external model.
- _Privacy rules_ for the description features (the bounded widening of `MAS-CON2`, all of them
  tested by `SEL-T-215` and `SEL-T-909`):
  1. They are off unless the operator sets `features = "description"`; the default is `project`.
  2. The hash key is a per-organization random secret of 32 bytes, kept like a credential in the
     organization's secret store, never logged and never sent to a proxy host. Rotating it resets
     the description weights only; the categorical weights and the labels' numbers are kept.
  3. A stored row holds the at most 256 signed bucket counts of the hashed grams, no word, no
     order beyond adjacent pairs and no text. Collisions at $2^{15}$ buckets merge words. Without the
     key the counts cannot be tied to words; with the key a word can only be confirmed by
     guessing it, so the key is the boundary and the rows are protected as the session history is.
  4. Only numbers go to a proxy host (`burn_hint`). The label row (counts plus numbers) goes only
     to the planner owner of the same organization over the limits-sync channel, never to another
     organization, a log, an audit event or a metric.
  5. Label rows are deleted after 90 days; the weights, an aggregate of $2^{15}$ numbers per head,
     are kept. Deleting an account or organization deletes its rows.
- _Model_: for each target $k \in \{b, S\}$ and $\tau \in \{0.5, 0.9\}$ a linear head on the log
  scale, $\hat y_{k,\tau}(x) = c_{k,\tau} + w_{k,\tau}\cdot x$, trained online with
  [AdaGrad](https://jmlr.org/papers/v12/duchi11a.html) on the pinball loss
  $\rho_\tau(u) = u\,(\tau - \mathbf 1[u<0])$. Targets are $y_b = \ln\big(U / \max(\text{span}, 1/6\ \text{h})\big)$
  and $y_S = \ln(U+1)$ for a finished session of $U$ units. The 0.9 head is lifted to the 0.5 head
  where they cross. Size: 4 heads $\times$ 2 arrays $\times$ $2^{15}$ f32 = 1 MiB; one prediction
  touches the session's nonzero features (at most about 600); one update runs at session end.
- _Ladder_ (the first rung with enough data answers; rung 1 is blended with rung 2 by weight
  $n/(n+\kappa)$, $\kappa = 20$): (1) the model, once $n \ge 30$ labeled sessions of the agent;
  (2) the empirical quantiles of the stratum agent $\times$ project class $\times$ origin of the
  last 90 days, once $\ge 10$ sessions; (3) the agent pool's per-session quantiles of the last 30
  days; (4) a catalog default; (5) none. The rung-4 default burn is
  $b_{\text{def}} = (1-\mu)\,\hat C_5 / (W_5\, n_{\text{cap}})$, so that on a fresh window the
  admission stage admits exactly the $n_{\text{cap}}$ sessions the concurrency cap allows today:
  an absent estimator reproduces current behavior, and the default total is unbounded.
- _Progress_: at age $a$ with $s$ units spent, the live session's burn is
  $b = \max\big(b_{\text{obs}},\ (1-w)\,\hat b_{0.9}\big)$ where $b_{\text{obs}}$ is the larger of its
  10-minute and 30-minute rates and $w = \min(1, a / 30\ \text{min})$, and its total is
  $S = \max\big(\hat S_{0.9},\ 1.5\,s\ \text{if}\ s > \hat S_{0.5}\big)$. A session that outlives
  its median is assumed to have at least a third of its spend still to come.
- _Labels_ (a killed or crashed session gives a lower bound: it updates the 0.9 heads only if its
  spend already exceeds the prediction): see the data-contract questions 15 to 18.
- _Aggregate_: for $N$ near-identical sessions of median $m$ and log-scale spread $\sigma$, with
  pairwise correlation $\rho = 0.3$ of their log totals, the mean is $M = N\, m\, e^{\sigma^2/2}$
  and the sum is taken as lognormal with $\sigma_N^2 = \sigma^2\,(\rho + (1-\rho)/N)$, so
  $Q_q = M\, e^{z_q \sigma_N - \sigma_N^2/2}$. This is what a campaign contributes to scheduled
  demand ([Mandatory demand](#mas-surplus)).

_Worked example_ (`orion-max` fixtures): a campaign of $N=20$ sessions with $m = 40\,000$ and
$\sigma = 0.9$ has per-session mean $59\,972$ and $M = 1\,199\,440$; $\sigma_N^2 = 0.81\,(0.3 + 0.035) = 0.27135$, $\sigma_N = 0.5209$;
$Q_{0.9} = 1\,199\,440\, e^{1.2816(0.5209) - 0.1357} \approx 2.04$ M units. The sum of the 20 per-session 0.9
quantiles ($40\,000\, e^{1.2816(0.9)} \approx 126\,763$ each) is $\approx 2.54$ M, 24% higher
than the aggregate figure ($2.54/2.04 = 1.24$); the campaign uses the aggregate, the per-session
gate the individual quantile.

<a id="mas-surplus"></a>

#### Mandatory and discretionary demand, projected surplus

Serves: MAS-AREQ1, MAS-AREQ3.

Demand on a model $M$ is of two kinds. **Mandatory** demand must be served by $M$: a session whose
model is named and not substitutable (`ModelIntent.substitutable = false`), such as a planned
adversarial review on a specific model. **Discretionary** demand can take another account or
model. The reserve protects the first; the depletion goal spends what is left on the second.

**Mandatory forecast.** Over $(t, s]$ it has two sources:

$$Q^{\text{man}}_M(t,s) = \theta_M\, Q_q^{\text{hist}}(t,s) + \hat D^{\text{plan}}_M(t,s) + z_q\, \sigma^{\text{plan}}_M(t,s)$$

- _Planned work_ (exogenous, deterministic when known): scheduled tasks and campaigns that name
  the model ([Scheduled-Tasks.md](Scheduled-Tasks.md)), operator-registered runs, and later the
  review-bench forecast ([Extension point](#mas-extension)). $\hat D^{\text{plan}}$ is the sum of
  the planned units that fall in the interval, from the aggregate of
  [the estimator](#mas-burn) for a campaign; $\sigma^{\text{plan}} = 0$ for a run of known size.
- _Historical mandatory share_: $\theta_M Q_q^{\text{hist}}$, the quantile forecast of
  [Per-model demand forecast](#mas-forecast) on sessions not planned, times the share
  $\theta_M$ that cannot move to another model.

The sum of a quantile and a deterministic term is slightly conservative, which is the safe side.

**Projected surplus.** The floor $F_M(t)$ of [Reserve planning](#mas-reserve) is computed from
$Q^{\text{man}}_M$ in place of $\theta_M Q_q$. The **projected surplus capacity** of $M$ is

$$\Sigma_M(t) = \sum_{a \in \text{Pool}(M)} c_a(t) - F_M(t),$$

the capacity in hand beyond what the mandatory forecast needs. It is reported per model with its
per-checkpoint profile. It can be zero or negative, and a negative value is the planner saying
the model is already over-committed: the hold is capped (`max-hold-fraction`), `reserve_infeasible`
is raised with the unfunded amount $F_M - \sum_a h_a$, and discretionary sessions treat every
holder of $M$ as last-resort (rule 2 of [Integration](#mas-integration)). Timing matters: planned work
that falls after a pool reset is funded by the capacity that reset brings ($\text{Arr}$), so the
same campaign gives a surplus on one day and a deficit on another (worked example below).

**Premature-depletion ledger.** Where earlier weeks show the model ran out before its window
closed, the forecast is raised. Each cut-off interval is recorded (`model_cut_off`); demand
during it is censored (the served count equals the capacity), so the realized demand of that week
is taken as served units plus the denied attempts the proxy and launchers recorded
([question 5](#data-contract-questions-for-account-limits)), or only as a lower bound when denials
are unrecorded. When at least 2 of the last 4 weeks were cut off, $Q^{\text{hist}}$ is multiplied by
$m_M = \max\big(1, \text{median}_w\ \text{realized}_w / \text{forecast}_w\big)$ over those weeks
(the lower bound when censored, which still raises it), and $m_M$ decays to 1 as clean weeks
arrive.

**Use in routing.** A discretionary slot scores `weekly_pressure` on the discretionary view
(already so, [Reserve planning](#mas-reserve)). For a slot that can take several models
(`likely` with `substitutable`), `w_surplus` adds $w_{\text{surplus}}\,\text{clamp}(\Sigma_M / \sum_a c_a,\,-1,\,1)$
to the pool accounts of $M$, so discretionary work flows to the model with room. It is a score
term (stage 4 of `MAS-INV1`): it cannot add or remove a candidate.

_Worked example_ (the pool of the [Reserve planning](#mas-reserve) example, $\theta = 0.6$, a
planned review campaign of 400 `orion-max` requests, $Q_{0.95}(0,2\text{d}) \approx 251$ and
$Q_{0.95}(0,5\text{d}) \approx 537$ at the two-checkpoint level $q_K = 0.95$, capacity in hand $300 + 120 = 420$, $a_2$ resets at day 2 with
a fresh window of 400):

- _Campaign on day 1_ (inside $(0, 2\text{d}]$): checkpoint day 2:
  $0.6\cdot 251 + 400 = 551$, $\text{Arr} = 0$, so 551; checkpoint day 5: $0.6\cdot 537 + 400 - 400 = 322$.
  $F = 551$ and $\Sigma = 420 - 551 = -131$. The hold is capped at $0.8 \cdot 420 = 336$
  (placed latest-reset first: 300 on $a_1$, 36 on $a_2$), `reserve_infeasible` shows the unfunded
  $551 - 336 = 215$.
- _Campaign on day 3_ (inside $(2\text{d}, 5\text{d}]$, after $a_2$'s reset): checkpoint day 2:
  $0.6\cdot 251 = 151$; checkpoint day 5: $0.6\cdot 537 + 400 - 400 = 322$. $F = 322$ and
  $\Sigma = 420 - 322 = 98$.
- _No campaign_: checkpoint day 2: 151; day 5: $322 - 400 < 0$; $F = 151$, $\Sigma = 269$.

<a id="mas-admission"></a>

#### Five-hour admission

Serves: MAS-AREQ2, MAS-AREQ4.

_Hypothesis_ (to be validated, [register E9 to E11](#mas-register)): whether a candidate session
fits an account's remaining 5-hour capacity is a yes/no question with a simple answer, taken
from the remaining capacity, the time left, and the burn of the live sessions and the
candidate; asking it for every launch keeps the breach rate under the bound without refusing
launches the account could take.

**Why a constraint and not a score.** Hitting the 5-hour limit stalls every concurrent session on the
account, and a stall longer than the cache lifetime (5 minutes or 1 hour by agent and plan; 5 minutes
for sub-agents) costs each of them a cold re-read of its context, so one error costs many sessions.
_(Research 2026-10-25, [S3](#mas-research): this is the mechanism the documents support; that the
limit hit itself invalidates a cache is a hypothesis for probe P8 to measure, and a real 429's
effect on a warm entry was never measured; the requirement's outcome does not depend on it.)_ The current
`five_hour_risk` term only ranks (and a concurrency cap of 2 is both too loose when sessions burn
fast and too tight when they wait on tests). Admission is therefore a hard filter between the
exclusions and the scores (`MAS-INV1`). `five_hour_risk` stays as a soft ordering among admitted
accounts.

**Every window of 24 hours or less is tested.** The gate runs once for each such window of the
account (`OD-5`), with that window's quantities in the inputs below; the candidate is admitted only
when it passes every one of them, and the window with the largest load is the binding one, whose
load and reset the decision reports. Independent quotas (a 5-hour and a daily window) are each
tested, never only the shortest.

**Inputs for account $a$** (all in the account's units): $\hat C_5$, the capacity of its 5-hour
window (`limit_value`; for a window that reports only `used_percent`, 100, so one percentage
point is one unit, unless a calibration from served units against `used_percent` as in
[Capacity units](#mas-forecast) exists; operator ruling 2026-11-15, via the campaign manager); $r_5$, the unused share of the window, with the age
$\alpha = \text{now} - \text{observed\_at}$; the reset instant $t_r$; for each live session $i$ its
burn $b_i$, spent $s_i$ and total $S_i$ (from [the estimator](#mas-burn), live sessions refined by
their own history); and the recent quantile $\delta$ of background drain (usage that did not pass
through Agent Harbor, [question 12](#data-contract-questions-for-account-limits); 0 if unknown).

**Window state.** If the window is open ($t_r > \text{now}$), $T = t_r - \text{now}$ and
$R_{\text{eff}} = \max(0,\ r_5\,\hat C_5 - (\textstyle\sum_i b_i + \delta)\,\min(\alpha, \alpha_{\max}))$,
with $\alpha_{\max}$ = `telemetry-max-age` (a reading older than that makes the gate unavailable
anyway): the observed remainder, less what the live sessions are assumed to have spent since the
reading.
If the window has closed or none is open, a new window opens with the next request:
$T = W_5 - (\text{now} - t_{\text{first}})$ where $t_{\text{first}}$ is the first request served
after $t_r$ (else $T = W_5 = 5$ h), and $R_{\text{eff}} = \hat C_5$ less the units served since $t_r$.
A window with no reset instant (continuously rolling) uses $T = W_5$ and ignores any return of
capacity, which is conservative.

**Reading hygiene.** Readings of one window come from several oracles (the limit headers of served
responses, the usage-body collector, the session history) and may lag, repeat, arrive out of order,
be dated in the future, or disagree. They are taken as follows. Readings are ordered by
`observed_at`; a duplicate changes nothing. An `observed_at` more than 2 minutes after now is
clamped to now, and more than 1 hour after is dropped, both with an audit note. Within one window
(reset instants within 60 s of each other) the used share does not decrease, so a later reading
below the largest one seen is lag and the largest stays until the window changes. One exception
covers an early reset or a credit that keeps the old reset instant (a cashed usage-reset token,
[question 24](#data-contract-questions-for-account-limits)): when the largest reading is older than
30 minutes and a lower reading is confirmed by a second reading at least 5 minutes after the
first, the lower value replaces the maximum and `window_credit` is recorded. Until then the
maximum stands, which is conservative. When two readings
within 2 minutes of each other differ by more than 20 percentage points, admission uses the larger
used share and `telemetry_contradiction` is recorded (the horizon terms use the newer one). A
reading that says `limited` outranks any lower used share until its reset instant. An observation
for an account outside the org's registry is dropped. A quantity that is not finite or is negative
makes the reading unusable, so the gate is `Unavailable`, and not clamped; a percentage above 100
is read as 100. Comparisons carry a relative tolerance of $10^{-9}$ in favor of admission, so an
exact fit is not lost to rounding (with the rung-4 default, two sessions fit a fresh window
exactly).

**Projected spend of one session over the window**, with $T$ the time left:

$$E_i = \min\big(b_i\, T,\ \max(0,\ S_i - s_i)\big)$$

(for the candidate $s = 0$ and $b, S$ its upper quantiles, 0.9 by default). The first term assumes
the session runs to the reset, the second caps it by its total.

_On summing upper quantiles._ The gate adds the per-session 0.9 projections. The sum is not a bound
on the 0.9 quantile of the total in either direction. For many independent sessions with light
tails it overstates it, and the overstatement grows with the number of sessions (the campaign
example of [the estimator](#mas-burn) is 24% high at 20 sessions); for sessions that move together
it is exact, not conservative; and a session whose spend has a rare large outcome above its own 0.9
quantile can make it understate, bounded tails included (two independent sessions that spend 1 unit
with probability 0.91 and 100 otherwise each have a 0.9 projection of 1, and their total exceeds 2
in 17% of windows). The breach rate of `MAS-AREQ2` therefore comes from no per-session quantile: the
margin $\mu$ and the quantile are calibrated against $\beta$ by experiment X4, which also measures
the sum against an aggregate quantile of the live set, before the sum becomes the shipped rule.

**The test.** With $\mu$ the safety margin (default 0.15), the **gate load** of the account is

$$L_a = \frac{\sum_{i \in \text{live}(a)} E_i + E_c + \delta\, T}{(1-\mu)\, R_{\text{eff}}}$$

and the candidate is **admitted** iff $R_{\text{eff}} > 0$ and $L_a \le \theta_a$, with $\theta_a = 1$,
or $1 - h$ ($h = 0.05$) while the account is _closed_. A denial of a candidate on an account that has
at least one live session sets `closed_since`; the account is open again when a candidate's load is
at most $1-h$, after 10 minutes without a denial, when its last live session ends, or when its
window resets. A denial on an idle account never closes it, so a request that nothing could admit
cannot lock itself out. The closed state is a small row (`account_gate_state`; in memory at the
proxy); an absent row means open, so the gate works statelessly and the hysteresis only damps
flapping. In rate form the test says the live
burn plus the candidate's must stay under $(1-\mu) R_{\text{eff}}/T$: with 20% of the window left
(1 h) and 60% of the capacity ($R = 0.6\,\hat C_5$), the allowed rate is $0.85 \cdot 0.6\,\hat C_5 / 1\text{ h}$,
2.55 times the average rate $\hat C_5/5$ h, so the account takes more concurrent sessions
than the cap would allow; with 60% of the time left and 20% of the capacity it takes fewer.

**Spend carried into the next window.** A session that outlives the reset keeps spending in the
window that follows, and the gate tests only new bindings, so nothing tests it again there. Each
live session's projected spend beyond the reset is therefore charged to the next window, and the
candidate is admitted only if that window takes it too. With $T$ the time left and $W_5$ the
window's length, the **carry** of session $i$ is

$$E^+_i = \min\big(b_i\, W_5,\ \max(0,\ S_i - s_i - b_i\, T)\big)$$

(for the candidate $s = 0$ and $b, S$ the same upper quantiles as in $E_c$): what remains of its
total once the current window has taken its share, at most one window at its burn; a session with
no total carries $b_i W_5$. The next window opens with its whole capacity, so its **carry load** is

$$L^+_a = \frac{\sum_{i \in \text{live}(a)} E^+_i + E^+_c + \delta\, W_5}{(1-\mu)\, \hat C_5}$$

and the candidate is admitted iff it passes the test above **and** $L^+_a \le \theta_a$. A denial
by the carry test is a denial like any other (it sets `closed_since` and ends as "When no account
passes" below says). When the window has closed or none is open, $T$ is the time left of the window
the next request opens, and its successor is charged the same way. A window with no reset instant
(continuously rolling) has no next window and no carry test: its test already projects over
$W_5$. After the reset the carried sessions are live sessions of the new window and its test counts
them through $E_i$. Near the reset $T$ goes to 0, so the current window's test admits almost anything
and the carry test is what decides: a burst admitted in the last minutes of a window cannot
exhaust the next one. _Status:_ 🚧 not implemented: the gate tests the current window only
([issue](../issues/2026-12-05-five-hour-admission-charges-no-spend-past-the-reset-so-a-burst-admitted-near-it-can-exhaust-the-next-window.org)).

**Availability and the concurrency cap.** The gate is _available_ when $\hat C_5$ is known (a
percent-only window's is 100, above), the
observation is no older than `telemetry-max-age` (default 15 min), and the candidate has an
estimator level (any rung; rung 4 is always present once the agent is known). Otherwise
(`Unavailable`) the per-account cap applies, bounded by the shipped cap of 2: the smaller of
`max-concurrent-per-account` and 2, so a larger configured cap is never reached without
admission (`MAS-INV4`, `OD-10`; manager decision 2026-11-15). No reason widens it. An account whose
5-hour limit is not `present` and that reports no window of 24 hours or less, read or not (`absent`, or
`unknown` with no `rolling_5h` row but a weekly reading) is not left to the configured cap untested: the weekly gate of
[Weekly-window admission](#mas-weekly-admission) decides it (`MAS-AREQ9`), within the configured cap
while it decides and at the smaller of the configured cap and 2 while it is `Unavailable` (a weekly
reading older than `telemetry-max-age`, no weekly reading, no estimator level; `OD-40`, `OD-41`). The
interim rule of `OD-40` gave such an account the configured cap with no test; the weekly gate is the
same case with the test, so it is never looser. A stale reading never takes the configured cap. An
account whose 5-hour limit is `present` has a binding window even when no `rolling_5h` row is stored;
that window is unread, so the account is `NoReading` and keeps the shipped cap whatever its weekly
reading (the weekly gate never replaces the 5-hour gate for it; a usable weekly reading must admit
as well). Every unavailable reason (no capacity, a missing or stale reading, unusable input, no
estimator level, an invalid setting) keeps the smaller of the configured cap and 2. When the gate is
available the configured `max-concurrent-per-account` is the only fixed bound: a very conservative
fail-safe against a wrong estimate, never below the shipped cap (`OD-10`).

**Every binding path.** The bound above (the configured cap while the account's gate decides, the
smaller of it and 2 while it is `Unavailable`) holds at every path that binds a **new** session to an
account, not only in the scored selection (the manager's direction of 2026-11-17): the hints that
start a new session (a session-affinity record of an AH session no longer live on its account, the
conversation record of `continues_native_session`, the device's `associated_account`), the proxy
host's load fallback (step 5 of
[Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md#which-account-a-session-gets))
and every implicit choice of the local launcher: each selection strategy (`balanced`, `default`,
`round-robin`, `highest-limit`) with its single-account shortcut, its fallbacks and its
every-account-at-its-limit choice, and the account resolution ahead of them (the single-active-account
shortcut, a task's account hint and the configured default account, which are preferences like the
proxy's hints: § Accounts known to be at a limit, rule 2), a local continuation's re-binding of a
session that is not `Live` (its persisted account, and its fallback inside the persisted policy), and
the choice a local launch makes for the launches it starts (the `ah review codebase` fan-out's account
for each reviewer, the account of the Manager's manifest-only triage launch). Such a choice is an
implicit choice, not the person's named account, so it is bounded where it is made; and where the
child binds later than the choice was made, it reaches the child as a preference the child re-checks
at its own bind (`--account-hint`, as a task's account hint), never as a named `--account`. None of them binds an account at its bound,
and none binds an account this stage refused (`MAS-INV2`, `MAS-INV32`); a hint, task hint or configured
default that would is not honoured and the launch spills to the selection. A strategy other than
`balanced` orders only the accounts with room; with none, the launch ends as the scored selection's
does (the gate's override or wait, else the outcome below for every account at its bound). An account held at a limit (FC10) is a fallback's last
resort only while no account that is not held is merely at its bound. The bound of each account is the one the selection library
computes from the same gate decision the scored selection takes (`new_binding_bound`), at both sites
(`MAS-INV7`). A session that is already live on an account is no new binding and is never refused by
the bound: the affinity record of an AH session that still has a capture session live on its account
(a relay reopening it, crash restore, `switch-os`), and a runtime switch, which moves a live session.
The local launcher has no capture session to read, so there a continuation is live on its account
while the session's row is `running` (`session_affinity::session_is_live`): its agent holds a slot.
A row in any other status starts a new agent and is a new binding: a `Dormant` session (`paused`,
`stopped`, or `interrupted` after a crash, whose process is gone), one `Session::deliver` has just
reserved as `Resuming`, and a forked or provisioning row.
A named account stays outside the bound (`MAS-INV5`), and so does the account the person picks at the
interactive "Select account" prompt, which is their choice as `--account` is. The only way past the
bound for a new session is the reasoned interactive override below.

_Status:_ ✓ Implemented at the proxy host (every hint, the scored selection and step 5) and in the
local launcher (every strategy, with its single-account shortcut, its fallbacks and its
every-account-at-its-limit choice, and the account resolution's single-active-account shortcut, task
hint and configured default account). The launcher's account resolution has no launch class and
selects as an interactive launch, so there a lone account at its bound takes `cap_override` with its
WARN and a hint or default at its bound spills; a scheduled caller that selects directly waits
(`concurrency_cap`). Assumption pending approval (EWS9 S2b): the account the person picks at the
interactive "Select account" prompt is their explicit choice and stays outside the bound, as
`--account` does. Implemented at the local continuation's re-binding too
(EWS9 S2c, `session_affinity::rebind_continuation`): a session that is not `Live` keeps its persisted
account only below its bound when the gate does not refuse it; otherwise it chooses among the
accounts its persisted policy permits through the admission-aware scored selection
(`select_credential_with_admission`, `balanced`), the persisted account included, so an account with
room is taken first and, with none, the gate's override or the logged `cap_override` applies, which
may keep the persisted account. Assumptions pending approval (EWS9 S2c): the continuation selects as
an interactive launch, as the launcher's account resolution does (it has no launch class, so a
continuation never waits); and at the launcher only a `running` row is live, so a crash-restored
session, whose row is `interrupted`, is a new binding there. Implemented at the two local paths that
choose an account for a child launch too (EWS9 S3): the `ah review codebase` fan-out
(`review::invocation::fan_out_accounts_via_policy`) plans through
`credential_selection::select_credentials_for_slots` (the live sessions of this device and the load
other devices report, the 5-hour and weekly gates, the configured cap and overdue boost; one slot per
reviewer, each counting the ones placed before it). The plan is made once, before any reviewer starts,
and the review loop starts reviewers in waves, so each reviewer's planned account reaches its launcher
as `--account-hint` (the envelope slot's `accountHint`), which the launcher honours only if the account
is still below its bound and not refused by the gate when that reviewer binds, and otherwise selects as
without it; the operator's `--account` reaches every reviewer as named. The Manager's manifest-only triage launch
(`repo_llm_policy::triage_account`) chooses through `select_credential_with_admission` among the
launch-usable accounts of this host that `[manager_agent.llm-policy]` permits; with none (no permitted
account is stored here, or it is a custom provider) the policy resolver's first permitted account
stands, as there is no stored account to bound. The triage account is handed to the Manager's
launch as `--account`: that launch starts at once, with no wave between the choice and the bind, and
the triage root it runs in holds no member, so a launch left to select for itself could choose an
account `[manager_agent.llm-policy]` does not permit. Assumption pending approval (EWS9 S3): both select
as an interactive launch (`ah review codebase` and `ah manager run` are the operator's launches in a
terminal, and no other class is defined for them), so a reviewer or a triage that no account can take
within its bound takes `cap_override` with its WARN, or the gate's logged override when the gate
refuses every account, and never waits. Every path that binds a new session is bounded.

**Several slots.** `select_assignments` for $N$ slots (and concurrent openings, which the proxy
serializes) places the slots one at a time; each admitted slot joins the live set at its
predicted burn before the next is tested, so a burst cannot all pass on the same snapshot. The
local launcher's fan-out (`ah review codebase`, one slot per reviewer) places its slots the same
way; a slot the selection no longer places (every account it could take is at its bound, or every
account is held at a limit) is chosen as one more launch of the same class with every slot before it
counted live, so it ends as "When no account passes" below says.

**When no account passes** (the eligible set after `MAS-INV1` stage 1 is nonempty but stage 2 is
empty), by launch class:

- _Interactive_ (an `ah` launch in a terminal or the TUI): never refused. The ranking offers, in
  this order, (1) any account that passes (when the operator named an account that fails, the
  alternate that passes, with the named account kept if the operator insists); (2) otherwise the
  account with the lowest load $L_a$ (ties: fewest live sessions, then score) with a warning that
  says by how much the projected spend exceeds the capacity, how many live sessions share the
  account and would lose their caches, and the earliest estimated admission time; the operator
  chooses launch, wait, or cancel. Without a terminal the launch proceeds on that account with
  reason `five_hour_override` (`weekly_override` when the weekly gate of
  [Weekly-window admission](#mas-weekly-admission) refused the account). A named `--account` is never
  refused: it launches with the same warning.
- _Scheduled or automated_: queued, never dropped. The caller (the scheduler,
  [Scheduled-Tasks.md](Scheduled-Tasks.md)) receives `Wait { eta, cause }`, where $\text{eta}$ is
  the earliest instant any permitted account would pass if its live sessions kept their
  burn and nothing else were admitted, so it is an upper bound on the wait (sessions that end
  admit earlier). With $B = \sum_i b_i + \delta$, the candidate's $b_c$ and $\theta$ the
  account's threshold, the load falls to $\theta$ after
  $\Delta^\* = \dfrac{(B + b_c)\,T - \theta(1-\mu) R_{\text{eff}}}{b_c + (1 - \theta(1-\mu)) B}$
  ($\theta = 1$ gives $b_c + \mu B$; clamped to $[0, T]$; the window's reset is the upper bound),
  because the left side shrinks faster than the right. The closed form ignores the totals that
  cap a session's projection, so the eta is checked by re-evaluating the gate minute by minute and
  the re-evaluation wins when they differ. The closed form covers the current window's test only;
  when the carry test refuses, the eta is the re-evaluation's, and it can lie past the reset. The request
  waits at most `queue-max-wait` (default 30 min), re-tested each minute and on every session end
  or reset; then, if the eta is later, it is handed back to the scheduler as `deferred` with its
  next attempt at the eta. The scheduler keeps a deferred request durably on its run
  ([Scheduled-Tasks.md](Scheduled-Tasks.md)), with the instant admission first deferred it: its
  `deferral_age_ms` and its `max-total-deferral` count from that instant across every retry and
  every restart of the scheduler, the daemon or the proxy, and a retry never resets them. After
  `max-total-deferral` (default 5 h 30 min, one window plus the
  queue wait) it is launched on the lowest-load account with `five_hour_override` and an audit
  event. Requests are served in the order of their class (mandatory scheduled work, which names a model
  it cannot replace, then other scheduled work, then automated work) and, inside a class, of their
  `deferral_age_ms` (oldest first, so no request waits forever behind newer ones). A smaller
  request of the same class may start ahead of a blocked larger one (backfill) at most 10 times; a request of a lower class may likewise start ahead of a blocked request of a higher class (backfill across classes, operator, 2026-11-14, OD-12), and each such start counts as one of the 10 bypasses. After the
  10 bypasses the blocked request reserves the account with the earliest eta; the reservation
  is dropped, and the request re-targeted, when that account is removed, disabled or expired.
  The waiting set holds at most `queue-max-depth` requests (default 1000); beyond it a new request
  is handed back at once as `deferred` with its eta, never dropped. A request larger than any
  account could admit even when idle ($E_c > (1-\mu)\hat C_5$) is tested with $E_c$ clamped to
  that value, so it waits for an idle account instead of blocking the queue.
- _Every account at its bound_ (stage 2 refused none, but every account it could still bind is at
  its concurrency bound, see "Every binding path" above, and no fallback has one below it): the same
  outcome by launch class. An interactive launch is bound above the bound of the account the load
  fallback's order puts first (not limited first, fewest live sessions, preference tier, earliest
  weekly reset, name), reason `cap_override`, with a warning that names the account's cap and its
  live sessions, logged at WARN at both sites; this is the reasoned override of the fail-safe cap. A
  scheduled or automated launch waits with cause `concurrency_cap` and a retry of one minute (the
  re-test period; a session's end is not predictable from the readings, so no eta is computed), and
  the proxy answers it `409 remote_proxy_admission_deferred`. The library decides it for both sites
  (`bound_exhausted_outcome`, `MAS-CON1`).
- _At the proxy_: the capture-session opening carries `launch_class` and `deferral_age_ms`. The proxy answers an interactive opening at once (account plus `selection_warning` when overridden; when no account passes admission the warning says so with a `retry_after_ms`, and the launcher shows the interactive gate of OD-25 before it starts the agent, a hypothesis for the milestones to settle),
  and an opening of another class that fails the gate with `409 remote_proxy_admission_deferred`
  (`retry_after_ms`, `cause`), which the device's scheduler treats as `Wait`.

**What the gate does not touch.** A named account and the continuing affinity of an AH session
still live on its account are bound without admission and without the concurrency bound
(`MAS-INV5`) but join the live set, and their forced overload is counted apart in the metrics of
`MAS-AREQ2`. The other hints (a session-affinity record of a session no longer live, the
conversation record, a restored or forked session's `associated_account`) and the load fallback of
step 5 are not ranked by the gate, but they never bind an account it refused or one at its
concurrency bound ("Every binding path" above); a hint that would is not honoured. A runtime re-bind after a rate limit applies admission to the alternates, and if none
passes takes the lowest-load alternate: a limited account cannot continue, so the switch never
fails. The re-bound session is the candidate with its own refined forecast (its observed burn,
not the launch-time prediction) and a zero spend on the new account, and its first requests
re-read the whole context into a cold cache
([question 29](#data-contract-questions-for-account-limits)).

**Observability.** Per account: $R_{\text{eff}}$, $T$, $L_a$ and the live burn sum, the
admission outcome per launch (`Admitted`, `Denied { load }`, `Unavailable { why }`,
`Overridden { overshoot }`), queue depth and wait by cause. Audit events `admission_denied`,
`admission_overridden`, `admission_deferred` carry ids, loads and times, never content.

_Worked examples_ (invented fixture `agy:a1`, $\hat C_5 = 100\,000$ units, $\mu = 0.15$):

1. _Room for more._ $r_5 = 0.6$, 1 h left, so $R = 60\,000$ and the budget is
   $0.85 \cdot 60\,000 = 51\,000$. Live sessions burn $12\,000$ and $9\,000$ per hour, the
   candidate $20\,000$. $L = (12\,000 + 9\,000 + 20\,000) / 51\,000 = 0.804$: admitted. A further
   candidate of $12\,000$ gives $53\,000/51\,000 = 1.039$: denied, eta
   $\Delta^\* = (53\,000 - 51\,000)/(12\,000 + 0.15 \cdot 41\,000) = 2\,000/18\,150 = 0.110$ h, 6.6 min.
2. _Same capacity, more time._ $r_5 = 0.6$ with 3 h left: budget $51\,000$ over 3 h is $17\,000$
   units/h, below the live $21\,000$: every candidate is denied.
3. _The total caps the projection._ $r_5 = 0.9$, 4 h left, budget $0.85 \cdot 90\,000 = 76\,500$.
   A live session at $10\,000$/h with 25 000 of its total left projects
   $\min(40\,000, 25\,000) = 25\,000$; a candidate at $20\,000$/h with total $S_{0.9} = 30\,000$
   projects $\min(80\,000, 30\,000) = 30\,000$. $L = 55\,000/76\,500 = 0.719$: admitted. Without the
   totals, $40\,000 + 80\,000 = 120\,000$ gives 1.569.
4. _Staleness._ The reading is 10 min old with $r_5 = 0.5$ and live burn $18\,000$/h:
   $R_{\text{eff}} = 50\,000 - 18\,000/6 = 47\,000$, budget $39\,950$. With 2 h left the live projection is
   $36\,000$ and a candidate at $3\,000$/h adds $6\,000$: $L = 42\,000/39\,950 = 1.051$, denied;
   without the correction the budget is $42\,500$ and $L = 0.988$ would have admitted it.
5. _Unavailable._ The reading is 20 min old (older than 15): the gate is unavailable and the
   cap applies: an account with 2 live sessions is excluded as today.
6. _Carry into the next window._ $r_5 = 0.5$, 30 min left, a fresh reading: budget
   $0.85 \cdot 50\,000 = 42\,500$. A live session at $20\,000$/h with $60\,000$ of its total left
   projects $10\,000$ here and carries $\min(100\,000,\ 50\,000) = 50\,000$; a candidate at
   $20\,000$/h with $S_{0.9} = 60\,000$ does the same. The current window gives
   $L = 20\,000/42\,500 = 0.471$, but the carry load is
   $L^+ = 100\,000/(0.85 \cdot 100\,000) = 1.176$: denied. Admitted, the two sessions would spend
   the whole next window in its first 2.5 h. A candidate with $S_{0.9} = 30\,000$ carries
   $20\,000$: $L^+ = 70\,000/85\,000 = 0.824$, admitted.

<a id="mas-horizon"></a>

#### Depletion horizon and pace

Serves: MAS-AREQ3, with MAS-AREQ1 and MAS-AREQ2 as limits.

_Hypothesis_ (to be validated, [register E12 to E15](#mas-register)): shortening the time over
which quota is "due", bounded by what the 5-hour constraint physically allows, drains accounts
faster without breaching the reserve or the gate, and a bounded boost for overdue accounts plus a
pace signal pull idle accounts in without creating oscillation.

**Target depletion horizon.** `horizon` (default 2 days; per agent and per account overrides)
replaces the full window in the time term of `weekly_pressure` for **unprotected** quota. For
account $a$ with weekly window $W_a$, $H_a = \min(\text{horizon}, W_a)$. Protected quota keeps its
reserve: the pressure is computed on the discretionary view $(c_a - h_a)/\hat L_a$, and a hold
still decays only as [Reserve planning](#mas-reserve) says. Two accounts of one agent can have
different horizons (a cheap seat drained in 2 days, a scarce one in 4).

**Life anchor.** The horizon is measured from $\tau_a = \max(\text{window start}, \text{last reset event})$,
not from the window start alone: after a provider's off-schedule reset the account begins a new
life and its deadline is $\tau_a + H$, so a mass reset never produces an instant overdue state.
The deadline is $d_a = \min(t_r, \tau_a + H^{\text{eff}}_a)$.

**Achievability.** The 5-hour constraint bounds throughput. With $\lambda_5 = \hat C_5 / W_5$
units per hour (the 5-hour limit spent in every window, back to back, so an upper bound: the
margin $\mu$ of the [admission test](#mas-admission) is kept on the remainder at each admission, so it
slows the spending of a window without capping it below $\hat C_5$), the earliest the full weekly
limit $\hat L_a$ can be spent is $H^{\text{ach}}_a = \hat L_a / \lambda_5$ hours; over $H$ days the
account can spend at most $H \cdot 24/5 \cdot \hat C_5$. The planner computes

$$H^{\text{eff}}_a = \min\big(W_a,\ \max(H_a,\ H^{\text{ach}}_a)\big)$$

and uses $H^{\text{eff}}$ in place of $H$ (`MAS-INV12`): the schedule it follows is the fastest
one that the constraint allows, not an unreachable one. It reports per account `target_deplete_at`
(from $H$), `attainable_deplete_at` ($\tau_a + H^{\text{ach}}_a$, never later than $t_r$),
`horizon_unreachable` (when $H^{\text{ach}} > H$) and `cannot_deplete_before_reset` with
`max_depletable_fraction` $= \min(1, W_a \lambda_5 / \hat L_a)$ (when $H^{\text{ach}} \ge W_a$).
A realized duty factor $\varphi$ (the share of the last 7 days the 5-hour window was in use) gives
the more honest figure $\hat L_a / (\varphi\lambda_5)$, reported as `projected_deplete_at`.

**Pressure.** $\text{tf}^{\text{eff}} = \text{clamp}\big((d_a - \text{now})/H^{\text{eff}}_a,\ \epsilon,\ 1\big)$ and
`weekly_pressure` is $W_{\text{pressure}}\,\text{clamp}(\log_2(\text{rf}^{\text{disc}}/\text{tf}^{\text{eff}}), -2, 5)$
with the other conventions of the shipped term unchanged (0 when the ratio is not positive).

**Overdue boost.** An account is _overdue_ when $\text{now} > d_a$ and its discretionary remainder
exceeds 2% of $\hat L_a$. It gets $B_a = W_{\text{over}}\,\min(1,\ (\text{now} - d_a)/O_{\text{sat}})$,
default $W_{\text{over}} = 20$ (the saturated pressure term is $5 \cdot 5 = 25$) and
$O_{\text{sat}} = 24$ h: bounded, growing with how overdue. It is a score term and applies only among
accounts that passed stages 1 to 3 of `MAS-INV1`, so it can raise concurrency on an account only up
to what the gate admits (`MAS-INV2`). An overdue account that fails the gate gets nothing and is
reported. **Sustained overdue** (overdue for `sustained-overdue-after`, default 12 h, while its
$\varphi < 1$) raises `horizon_too_aggressive` with the smallest horizon the realized plan
supports, $\lceil \hat L_a /(\varphi\lambda_5) \rceil$ rounded up to half a day, because the
cure is a different setting or more work (the [advisor](#mas-advisor)), not a harder chase.

**Pace feedback.** Within the surplus an account may run ahead of or behind its schedule. The
required rate is $\rho_{\text{req}} = \min\big(\lambda_5,\ \text{rem}_a / \max(d_a - \text{now}, 1\ \text{h})\big)$
for $\text{rem}_a$ the discretionary remainder in units, the actual rate $\rho_{\text{act}}$ the
exponentially weighted consumption rate (half-life 6 h, served plus background), and
$\pi = \rho_{\text{act}} / \rho_{\text{req}}$. With $s = \log_2 \pi$ and a deadband $\mathrm{db} = \log_2 1.15$,

$$P_a = -W_{\text{pace}}\ \text{clamp}\big(s - \text{clip}(s, -\mathrm{db}, \mathrm{db}),\ -2,\ 2\big),$$

so an account _behind_ its pace gets a positive priority and one _ahead_ a negative one, no effect
inside the deadband, at most $\pm 2 W_{\text{pace}}$ (default $W_{\text{pace}} = 2$). It is
slow (the rate is smoothed) and bounded, so it cannot oscillate faster than the smoothing.

**Banked usage-reset tokens.** A token whose headless trigger is confirmed does not extend the
horizon: it is a second life that begins when the first is depleted, with its own anchor
$\tau = $ the spend time. Depleting the first life early is what makes the token cashable, which
is the [concentrate-to-unlock](#weekly-limit-resets-and-capacity-planning-provider-gated) bias; the
two compose by adding scores, and neither can pass the gate. Unconfirmed tokens count for 0. When
a provider-wide reset is **announced** for $t_m$, every account's deadline is capped at $t_m$ and a
token is not cashed if the capacity it would restore before $t_m$, $\min(\hat L_a, \lambda_5 (t_m - t_c))$,
is smaller than the capacity it would forfeit by expiring.

**Mass resets.** A reset is _off-schedule_ when an observation reports a fresh window while
$\text{now} < t_r - 2\ \text{h}$ (more than the 1 hour by which a daylight-saving change can move a calendar-based reset); a _mass reset_ is one seen on at least two accounts of a provider
(at least half of them) within 10 minutes. It is an event: holds are re-planned (the checkpoint
passed), the life anchors move to the event time, the pace averages restart, and the burst of
demand after it is bounded by the gate on each account, not by a special rule.

_Worked examples_ ($\hat C_5 = 100\,000$, so $\lambda_5 = 20\,000$/h;
$W_a = 7$ d $= 168$ h; $H = 2$ d $= 48$ h):

1. _Horizon against the full window._ $\hat L_a = 600\,000$ gives $H^{\text{ach}} = 30$ h, so
   $H^{\text{eff}} = 48$ h. One day in with 80% left: $\text{tf}^{\text{eff}} = 24/48 = 0.5$, the ratio is
   1.6, $\log_2 = 0.678$, term $5 \cdot 0.678 = 3.39$. Over the full window, $\text{tf} = 144/168 = 0.857$, ratio
   0.933, $\log_2 = -0.0995$, term $-0.50$.
2. _Unreachable horizon._ $\hat L_a = 2\,000\,000$: $H^{\text{ach}} = 100$ h $= 4.17$ d, so the 2-day
   horizon is `horizon_unreachable` and the schedule follows 4.17 days. $\hat L_a = 960\,000$ is
   exactly the 2-day limit ($48 \cdot 20\,000 = 960\,000$, which is $9.6 \cdot 100\,000$).
   $\hat L_a = 3\,500\,000$: $H^{\text{ach}} = 175$ h $= 7.29$ d $> 7$ d, so
   `cannot_deplete_before_reset` with $\text{max\_depletable\_fraction} = 168 \cdot 20\,000 / 3\,500\,000 = 0.96$.
3. _Overdue._ $\hat L_a = 600\,000$, 3 days in, 40% left (240 000 units, above the 2% floor),
   $d_a$ at day 2: overdue 24 h, boost $20 \cdot \min(1, 24/24) = 20$; at 12 h overdue, 10. The
   pressure term is saturated at 25. A fresh-window account scores at most $10$ (`new_window_bonus`) $+$ its own pressure.
4. _Pace._ 320 000 units remain and 20 h to the deadline: $\rho_{\text{req}} = 16\,000$ (below
   $\lambda_5$). With $\rho_{\text{act}} = 6\,400$, $\pi = 0.4$, $s = -1.322$, $\mathrm{db} = 0.2016$,
   $P = -2(-1.322 + 0.2016) = +2.24$ (behind). With $\rho_{\text{act}} = 24\,000$, $\pi = 1.5$,
   $s = 0.585$, $P = -2(0.585 - 0.2016) = -0.77$ (ahead). With $\pi = 1.1$ ($s = 0.1375 < 0.2016$), $P = 0$.
5. _Mass reset._ The window started at $t_0$ and a mass reset arrives at $t_0 + 84$ h with the
   new reset 168 h later. Anchored to the window start the deadline $t_0 + 48$ h is 36 h in the
   past (overdue at once). Anchored to the event, $d = t_0 + 84 + 48 = t_0 + 132$ h.

<a id="mas-integration"></a>

#### Integration into selection

Serves: MAS-AREQ1, MAS-AREQ2, MAS-AREQ3, MAS-AREQ4, RAR-AREQ4, RAR-AREQ6, RAR-AREQ8.

**Composition** (`MAS-INV1`). A launch is decided in four stages, each acting only on what the
previous one left:

1. _Eligibility_: the hard exclusions of `Auto`, the named account, session affinity, the
   repository policy, tenant scope, the entitlement exclusion of `MAS-AREQ6` (rule 0 below) and
   rule 1 below. Nothing after this stage adds a candidate.
2. _Five-hour admission_ ([Five-hour admission](#mas-admission)): keeps the candidates that fit
   their account's remaining 5-hour capacity. If none does, the fail-open path of that section
   applies (interactive: least-harm account with a warning; scheduled: bounded wait; at the proxy
   as described there), and the stages below rank the least-harm set.
3. _Reserve tier_ (rule 2): among the admitted, non-holders rank before holders.
4. _Score_: `Auto`'s components with the changes of rule 4 and the terms of
   [Depletion horizon and pace](#mas-horizon): `weekly_pressure` on the horizon and the
   discretionary view, the overdue boost, the pace term, `w_surplus`, `w_model_need`.

So a gate-passing holder beats a non-holder that fails the gate (`ReserveBreached` on the holder),
and an overdue account that fails the gate is not drawn: the 5-hour constraint is never
outbid (`MAS-INV2`). Stage 2 binds new sessions only (`MAS-INV3`).

**Inputs added to `select_assignments`.**

- `AdmissionInputs`: per account the 5-hour window reading and its age, $\hat C_5$, the live
  sessions with their burn, and the gate state; per slot the `SessionForecast` of the
  [estimator](#mas-burn) and the launch class. Without them, stage 2 is `Unavailable` and the
  concurrency cap applies.
- `ReservePlan`: per scarce model, the hold path per account (piecewise in time, see
  [Staleness](#mas-placement)) and the floor; read-only. `select_assignments` in
  `crates/ah-credentials/src/selection.rs` returns account names only (`AccountAssignment`), so
  the reasons below are produced by its callers from the plan the library returns with the
  ranking.
- `ModelIntent { requested: Option<ModelId>, likely: Vec<(ModelId, f32)>, substitutable: bool }`,
  per slot: `requested` from `--model`, a repository or agent default, or the session's current
  model; `likely` from the agent's configured default and the session's history when none is
  named; `substitutable` when the session accepts another model. An assignment that substitutes
  carries the model it substitutes ([Need and state](#mas-entitlement)).

**Rules**, added to `Auto` and evaluated in this order:

0. _Entitlement exclusion_ (`MAS-AREQ6`, [Entitlement gating](#mas-entitlement)): an account whose
   entitlement state for the session's need is `not_entitled`, `not_entitled_last_known`, or
   `unknown` where the need requires a known entitlement, is removed from the candidates before
   any other rule, for every launch class; the way through is the explicit confirmation or naming
   of the escalation, never a score. Unlike rule 1 this exclusion does not relax when it would
   leave no candidate, because its staleness is already bounded by the state function and an
   interactive launch is answered by the escalation instead. A named account is not removed: it proceeds
   with a warning.
1. _Access exclusion_ (narrow): an account the operator excludes for the `requested` model
   (`exclude-models`) is a hard exclusion. An account whose map says `denied` from an observation
   is excluded only while another candidate remains; otherwise the exclusion is ignored (audit
   `model_access_unknown`) so that a stale denial can never leave a launch with no account.
   `unknown` and `granted` are never excluded.
2. _Reserve protection_: a slot is _expected to draw_ $d$ units in $u_M$: its own `total_p90` from
   the [estimator](#mas-burn) when the estimator answers, else the median draw of a session
   of that agent over 30 days. An account's **free discretionary quota** is
   $c_a - h_a - \sum_i \max(0, S_i - s_i)$, its discretionary quota less the expected remaining
   draw of the sessions already bound to it (their 0.9 totals less what they have spent, as in
   [admission](#mas-admission)), and $h_a$ the holds of every policy class on the account
   ([Policy classes](#mas-placement)). For a slot that is not $M$-pinned (or is $M$-pinned in a
   class the hold was not placed for), an account is a **holder**
   when its free discretionary quota is below $d$; it re-enters the ordinary pool only when that
   quota is at least $1.5\,d$ (a hysteresis band against flapping). A holder is a
   **last-resort** candidate: ranked below every non-holder candidate, whatever the scores. An
   account with a hold but enough discretionary quota is an ordinary candidate scored on the
   discretionary view (rule 4). When only holders remain, the best-scoring holder is drawn anyway
   and the reason is `ReserveBreached`: the reserve never refuses a launch (the same fail-open
   rule as `PolicyFallbackMostRecentlyUsed` locally and `load_fallback` at the proxy).
3. _Model need_: for an $M$-pinned slot, accounts without access are excluded by rule 1 and the
   remaining pool is scored by the ordinary components on the full view. `w_model_need` adds a
   bonus to pool accounts for a slot whose `likely` mass on $M$ is high but whose model is not
   named, so that an unnamed session lands where its probable model is reachable.
4. _Scoring_: `weekly_pressure` is computed on the discretionary view for non-pinned slots
   ([Reserve planning](#mas-reserve)); all other components are unchanged.

**New `PolicyWeights`**: `w_reserve` (the soft counterpart of rule 2, used for ordering among
holders), `w_model_need` (rule 3), `w_surplus`, `w_over`, `w_pace` and the horizon, margin and
queue settings of [Operator controls](#mas-controls); all default to values chosen with the
simulation harness ([Experiments](#mas-experiments)).
Hard exclusions are unchanged: nothing here can add an account to a set the hard exclusions or
the repository policy removed.

**New `SelectionReason` variants** (additive). There are two enums today, and both change:
`SelectionReason` in `crates/ah-cli/src/agent/credential_selection.rs` (the local launchers,
`Display`-formatted) gains `ReserveProtected { model }` (a non-holder was preferred because a hold
existed), `ModelAccess { model }` (chosen as the account that reaches the model),
`ReserveBreached { model }`, `ModelAccessUnknown` (planning degraded, current `Auto`),
`FiveHourAdmitted` (the gate admitted and its load is in the audit event),
`FiveHourUnavailable { why }` (cap applied), `FiveHourOverride { overshoot }` (nothing passed or
the operator insisted), and `Deferred { eta, cause }` (the only non-account answer, for scheduled
or automated launches).
`SelectionReason` in `crates/llm-api-proxy/src/remote/selection.rs` is `Copy` with a wire
spelling (`as_str`/`parse`), so it gains payload-free variants `reserve_protected`,
`model_access`, `reserve_breached`, `model_access_unknown`, `five_hour_admitted`,
`five_hour_unavailable` and `five_hour_override`, and the model id travels in a
separate optional `selection_model` field of the capture-session answer (the override's
`selection_warning` and the deferral's `409 remote_proxy_admission_deferred` are described under
[Five-hour admission](#mas-admission)). The two enums stay
distinct; the parity test compares the reason kind and model.

**Mid-session model switches.** The selector is consulted when a session is bound and when the
runtime switcher re-binds. A session on account $a$ that switches to a model $a$ cannot serve
(`denied`) is re-bound by the same path as a rate-limit switch (RAR-AREQ4), subject to the
repository policy, choosing among `Pool(M)` with rule 3; an `unknown` access is tried on the
current account first. A session that switches to a scarce model counts as an $M$-pinned slot from
then on.

**Affinity and wait-out.** The hold constrains **new bindings only**: steps 4 and 5 of the proxy
selection, local `select_assignments`, and a runtime switch's choice of target. A session already
bound to a holder (RAR-AREQ6 affinity record, `associated_account`, a named `--account`) keeps
running, and its draw is ordinary consumption of the account; the plan accounts for it in the next
run. Rule 2 counts what those sessions are still expected to draw, so a new discretionary slot does not
bind where their remaining draw would reach the hold. A bound session that outruns its 0.9 total
can still drain a hold below the floor between runs; the next run re-places the floor on the
remaining pool accounts, raises `reserve_underfunded` when it cannot, and never evicts a session. At the proxy, step 5 (load fallback) ignores holds, as it ignores the other soft
terms, and keeps its reason. The wait-out rule (RAR-AREQ8) is unchanged: it compares the reset time to $N$ minutes and
keeps the associated account. When it decides to _switch_, the alternates are ranked by rules 1 to 4
above, so a switching non-pinned session avoids holders.

**Observability.** `ah credentials status` and the WebUI Credentials page add, per scarce model:
the pool, the hold per account and the floor, days to the next checkpoint, the cover $N_a$, the
forecast $Q_{p50}/Q_{p90}$ against the demand so far this window, `confidence`, plan age, mode, and
the last decisions (`ReserveProtected` and `ReserveBreached` counts), and `reserve_infeasible`
or `reserve_underfunded` (holds drained below the floor by bound sessions) when raised. A scarce
model with no plan is shown as `unplanned`, with the inputs it lacks (no `granted` account, no
calibrated capacity, no usable forecast) and its pool, so its access is never shown as protected
(`MAS-AREQ1`). Metrics:
forecast coverage and pinball loss per model, breaches per day, and `model_cut_off` events (the
outcome that `MAS-AREQ1` forbids). Audit events `reserve_plan_computed`, `reserve_hold_applied`,
`reserve_breached` and `reserve_infeasible` carry model id, account id, amounts and plan epoch,
never content.

<a id="mas-placement"></a>

#### Placement: one planner library, two selection sites

Serves: MAS-AREQ1, MAS-AREQ2, MAS-AREQ4, MAS-CON1, RLP-AREQ1 (gap G1).

**One library.** A pure crate, `ah-capacity-planner` (no I/O; depends on `ah-account-limits` types),
holds the access-map rules, the estimator, the floor and the placement. `ah-credentials` calls it
from `select_assignments`; the proxy host calls the same entry points from its step 4 of
[Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md#which-account-a-session-gets).
There is no second implementation of any formula.

**Model intent at the proxy.** The proxy binds an account when the capture session opens, before
any request carries a model. The opening request therefore gains an optional `model` field (a
`model_id` only, from `--model`, the repository or the agent default); absent, `likely` comes from
the host's agent default and the history of the AH session id. A later request for a model the
bound account denies is a model-not-available fault and re-binds through the runtime switch
(RAR-AREQ4). This is an addition to the G1 protocol and is listed under the data-contract questions.

**Who computes.** The fleet hub is the planner owner (OD-18): it owns the account limits store for
the fleet, plans, and serializes admission (OD-13). Where the org uses the server (multi-device
sync, AL17) the server owns the store for its account set, and a deployment without a hub names a
`planner-owner` (never elected); only then is it the daemon of the device or proxy host that holds the accounts. Without a server, an account used from two sites (a device and a proxy
host that both hold its credential) has two owners that cannot see each other's demand; each plans
with its own demand and the outcome is claimed per site only. The operator can name the owner
(`planner-owner`), and the plan then excludes the other site's accounts from its holds. It runs on a timer (every 10 minutes) and on events (a window reset, a
`limited` observation, an access-map change). The result is a `reserve_plan` row set: `org_id`,
`model_id`, `class_id` (the policy class the hold serves, below), `owner`, `term`, `epoch`, `computed_at_ms`, `valid_until_ms`, `mode`, `confidence`, and
per account the hold path `(from_ms, hold)` breakpoints derived from $F_M(t)$ and its placement.
A site applies a plan only in the order of `(term, epoch)` (`MAS-INV14`): an owner that takes over
(after a partition or a rename of `planner-owner`) starts a higher `term`, so a delayed plan of the
previous owner, even with a higher `epoch`, is ignored, and the holds of two owners are never
merged. A partitioned owner keeps planning for the accounts it can see; the sites it cannot reach
fall back to their last plan and then to the current `Auto` as under Staleness.

**How each site gets it.**

- _Local launches_ (`ah agent start`, the direct launchers) read the plan from the local daemon
  database, which is the synced copy when AL17 is on.
- _The proxy host_ reads it from its own database. When the host is the AL17 server, or a sync
  device of it, this is the same row set; a host that runs alone computes its own plan from its
  own limit book and the demand of the devices that route through it.
- _Demand_ for a model is observed where requests are served; when accounts are used both locally
  and through the proxy and one owner exists (the server, or a named `planner-owner`), that owner
  sums both, so the two sites never plan the same account separately.

**Policy classes.** The pool is filtered by repository policy per session (RAR-AREQ1/2). A
_policy class_ is a distinct set of accounts a session may bind (its `allowed-accounts` set, restricted
to the accounts of its agent), seen in the last 7 days and kept as an opaque class id, not repository
names; a session with no restriction is in its agent's full-pool class. The classes
share accounts, so they are planned **jointly**: one computation places every class's floor, each
class's holds only on accounts that class permits, and an account that several classes share
carries the sum of their holds on it. The placement funds every floor whenever some placement can:
at each checkpoint it is a flow from each class's floor to the accounts the class permits, bounded
by what each account can hold (in shares of a shared window, as in § Shared windows), solved for
the largest total placed; among the placements that reach it, the one that holds on the latest
resets is taken (the order of § Where the floor is held as the cost, its ties, then class id), so
the result does not depend on the order in which classes are listed. A flexible class's hold
therefore moves to another account it permits before a restricted class's floor is cut. Only what
no placement can fund is a shortfall: those holds are scaled down in proportion to value, and
`reserve_infeasible` names the classes cut and the saturated accounts they permit. The `reserve_plan` rows are keyed by class
(`class_id`), so the plan says which class each hold protects. **Every selector honours every
class's holds:** in rule 2 of [Integration](#mas-integration), $h_a$ is the sum of all classes'
holds on the account, and a hold on model $M$ is drawn only by an $M$-pinned slot of the class it
was placed for. So a session of one class never spends a hold placed for another, and a class's
floor is protected on shared accounts as on its own. A session whose class has no rows yet (first
seen since the last computation) honours every hold and draws none, and its class joins the next
computation, which the first sighting of a class triggers like an access-map change.

**Concurrency.** The hold is a floor in absolute units, not a lock. Two selectors drawing in
parallel can overshoot by at most their in-flight draw over the staleness bound; the floor adds a
safety margin $m = n_{\text{sel}} \cdot b_{\max} \cdot \tau$ (selectors, largest per-session burst
rate, plan staleness bound). The proxy keeps serializing unnamed openings (its existing rule), so
within one site the cap holds exactly. Locally the admission test and the registration of the
admitted session in the session registry are one transaction per account, so two `ah agent start`
processes on one device cannot both pass on the same snapshot (`MAS-INV13`). Across sites the
planner owner is the admission owner (OD-13): every site asks it to admit an opening of the
account, and it serializes the openings, so the cap holds across sites as it does within one.
Only where no planner owner exists does each site that holds the account's credential decide
from its own snapshot. For an account selected from $n_{\text{sel}} > 1$ such sites whose
sessions reach each other's live set within the reading interval, the gate reduces
$R_{\text{eff}}$ by $(n_{\text{sel}} - 1)\,\hat E_{0.9}$, the agent's 0.9 projected spend of one
session (one candidate in flight per other site). Where the sites cannot see each other's
sessions, each site tests against $1/n_{\text{sel}}$ of the budget, so the sum of what they admit
never exceeds it, at the price of an idle share at a quiet site.

**Staleness and fail-open.** The plan carries its hold path, so a stale plan still decays with the
clock. It is honored until `valid_until_ms` plus a grace of 6 hours, then ignored: selection is the
current `Auto`, with the audit note `reserve_plan_stale`. A missing, unparsable or unauthorized
plan is the same case.

**Admission, horizon and pace at both sites.** Stage 2 and the horizon terms are computed by the
same library at both sites, from the site's own inputs, and are _not_ part of the stored plan: the
admission reads the live window reading, the live sessions and the estimator at selection time, so
a stale or missing plan never disables it. Locally the inputs come from the daemon database (limit
store, session registry, gate state row); at the proxy host from its limit book (every response it
serves refreshes the 5-hour reading, so its telemetry is usually fresher than a device's), its
open capture sessions and an in-memory gate state. The estimator's weights are trained where the
session history lives (the planner owner) and read as a small versioned artifact (`burn_model`,
at most 1 MiB); a host without one uses rungs 2 to 4. The opening request gains, besides `model`,
the optional fields `launch_class` (`interactive` by default), `deferral_age_ms`, and `burn_hint`
(`burn_p90`, `total_p90`, `model_version`), the numbers the device's own estimator computed from
the task description, so that no description and no feature leaves the device toward the proxy.
The proxy clamps each number of a hint from below at one fifth of its own 0.9 figure for the
stratum (`burn_p90` at its burn, `total_p90` at its total), so the candidate's projected spend $E_c$
is never below one fifth of the one the proxy computes itself, and ignores a hint with an unknown
`model_version`; a device therefore cannot buy admission with a forged estimate beyond that bound.
The live burn it observes replaces the hint after 30 minutes. Fail-open is per mechanism: a missing
reading makes the gate `Unavailable` (the cap), a missing estimate rung 4, a missing plan the
current `Auto` for holds, and none of the three affects the others.

**Opening protocol.** An opening is idempotent on `(agent, ah_session_id)`: the proxy's affinity
record (step 2) answers a repeat with the same account and is not refused for load (its capture
session counts as live load while it is used, step 3), and a `409` creates no state except the gate
row and an audit event, so a retry is a fresh test that carries `deferral_age_ms`. The proxy rejects
unknown request fields today (`deny_unknown_fields` on `CaptureSessionRequest`), so a device sends
`model`, `launch_class`, `deferral_age_ms` and `burn_hint` only to a proxy host that advertises them
([question 27](#data-contract-questions-for-account-limits)); a proxy answers `409` only to an
opening whose `launch_class` is not `interactive`, and only a device that understands the answer
sends one. The error code follows the `remote_proxy_*` family:
`remote_proxy_admission_deferred` with `retry_after_ms` and `cause`.

**Cross-tenant safety.** Plan rows, buckets and the access map are `org_id`-scoped like the limit
store. The proxy answers a device with the bound account and `selection_reason` only, never the
hold, the floor or another account's usage. A device sees holds only for accounts it may already
see in the limit store.

<a id="mas-hub-state-inventory"></a>

**Hub state inventory against `MAS-INV29` (MRP9, read 2026-12-01).** The table records where each
piece of planning, admission and selection state lives today. It covers
the hub's state and the proxy state a second proxy or a restarted hub
depends on. A "defect" row is a datum that is neither a row nor a pure
function of rows; each one has an issue. The hub-wide gaps in the server
process that block two replicas (G1-G9) are listed in
[Durable-Execution-State-and-HA.md § 10](Durable-Execution-State-and-HA.md#10-hub-high-availability-on-postgresql)'s
plan, `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`.

| State                                                                      | Where it lives today                                                                                                                                                            | Against `MAS-INV29`                                                                                                              |
| -------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| Planner owner and `(owner, term, epoch)` lineage, reservations, burn model | Not implemented (MRP8)                                                                                                                                                          | Built database-first by MRP8, with the planner-owner lease of FHA-AREQ8                                                          |
| Admission owner and the opened-session ledger                              | Not on the hub. The 5-hour gate is a pure library (`ah-credentials/src/admission.rs`) run by the launcher and the proxy. The proxy keeps `account-admissions.json`.             | Built database-first by MRP8 (OD-13)                                                                                             |
| Limit book (`limited_until`, windows, gate hysteresis, bounds, episodes)   | The proxy's memory (`llm-api-proxy/src/remote/selection.rs`, `BookInner`). Windows also reach the hub's database through ingest.                                                | Defect: [issue](../issues/2026-12-01-the-limit-book-lives-in-the-proxys-memory-so-a-second-proxy-or-a-restart-loses-it.org)      |
| Live load per account                                                      | The proxy's memory (`LiveBindings`). Other devices' load arrives only through the view.                                                                                         | Defect: [issue](../issues/2026-12-01-live-load-per-account-is-held-only-in-each-proxys-memory.org)                               |
| Claim ids                                                                  | `credential_pool_claims`, one open claim per account by a partial unique index                                                                                                  | Satisfied. The claim executor needs the lease of FHA-AREQ8.                                                                      |
| Account-limits view                                                        | A cache rebuilt from the database (≤ 10 s on PostgreSQL through the change digest). It also reads `accounts.toml`, a local file.                                                | Defect: the local file ([G6 issue](../issues/2026-12-01-hub-ha-g6-the-server-keeps-state-in-local-files-in-postgresql-mode.org)) |
| Sticky session-to-account bindings                                         | The proxy's state directory (`capture-sessions/`, `session-affinity/`, `account-bindings.json`); the hub keeps the latest binding per account (`account_limit_latest_bindings`) | Not hub state. With two proxies the client names the bound account (FHA-AREQ9).                                                  |
| Proxy registrations, device tokens, revocations                            | `llm_proxy_registrations`, `llm_proxy_tokens`                                                                                                                                   | Satisfied                                                                                                                        |

<a id="mas-advisor"></a>

#### Capacity-balance advisor (staged)

Serves: MAS-AREQ5.

_Hypothesis_ (to be validated, [register E18/E19](#mas-register)): the two quantities the operator
pays for, accounts and hosts, leave different fingerprints in the waiting times, so splitting the
wait by cause says which one is short; and a lever's effect can be estimated by replaying the
recorded week through the same selection library with the lever applied.

**Inputs from this spec**: the admission outcomes and queue waits (cause `five_hour`), the
quota use and the projected waste of the [horizon](#mas-horizon), the idle account-hours. **Inputs
from outside this spec**, which it consumes and does not define: the task backlog, host CPU and
RAM capacity and utilization, and the reason a queued task waits for resources, all owned by the
scheduler and fleet specs ([Scheduled-Tasks.md](Scheduled-Tasks.md),
[Task-Resource-Management.md](Task-Resource-Management.md),
[Self-Hosted-Fleet.md](Self-Hosted-Fleet.md), [Task-Orchestration-SDK.md](Task-Orchestration-SDK.md)).
The minimal read interface it needs from them is `FleetLoadSnapshot { queued: [{ class, waiting_since_ms, blocked_on }], host_cpu_used, host_cpu_total, host_ram_used, host_ram_total }`
with `blocked_on` one of `resources`, `schedule`, `dependency`; the admission wait is added by this
spec as `five_hour`. Without the snapshot the advisor reports only what the quota side shows.

**Stage 1 (signals only).** Per day and per hour, per agent:

- $W_{\text{5h}}$: minutes launches waited because every permitted account failed admission, per account;
- $W_{\text{res}}$: minutes launches waited for CPU or RAM (from the scheduler);
- $u$: served units over the most the gates allow, $\sum_a (1-\mu)\hat C_5 \cdot 24/5$ per day;
- $w$: the projected wasted fraction at the next resets ([horizon](#mas-horizon));
- $z$: account-hours with load $L_a < 0.3$ while no launch waited (idle with no work).

Diagnosis (defaults are hypotheses): _accounts short_ when $W_{\text{5h}} \ge 20$ min per account-day and
$W_{\text{res}} < 10$; _hosts short_ when $W_{\text{res}} \ge 20$ min and $W_{\text{5h}} < 10$ and gate load
is low; _both short_; _excess quota_ when $u < 0.4$, $w > 0.25$ and no launch waited, for two
consecutive windows; _balanced_ otherwise; _insufficient data_ below 3 days of signals. Stage 1
changes nothing and recommends nothing.

**Stage 2 (recommendations).** Each lever has a cost model that the operator fills in
(`[credentials.capacity-advisor.levers]`; no price is shipped): cost to pull, lead time, whether
and how fast it reverses, and the effect model.

- _Plan more work_: operator time only; immediate; reversible; absorbs idle quota up to the
  projected waste.
- _Raise CPU/RAM_: host-hours at the operator's rate; minutes to hours; reversible by the hour;
  removes $W_{\text{res}}$ in proportion to the added slots.
- _Lower CPU/RAM_: saves host-hours; reversible; offered only when utilization is low and
  $W_{\text{res}} = 0$.
- _Add an account_: subscription price; a monthly commitment and hours to days of credential
  onboarding; reversible at a billing boundary; adds $\lambda_5$ per hour and $\hat L$ per window.
- _Remove an account_: saves its price; effective at the billing boundary; refused when it would
  leave a scarce model's pool infeasible ([Reserve planning](#mas-reserve)).

The recommendation is the lever with the lowest cost per unit of wait or waste removed, with the
effect estimated by replaying the last 7 days of recorded metadata through the same library with the
lever applied, and it is withheld when the data are insufficient or the estimated effect is
within the replay's own noise.

<a id="mas-extension"></a>

#### Extension point: review-bench

Serves: MAS-CON4, MAS-AREQ1.

A future review-bench campaign is expected to publish per-model review value scores and review
demand forecasts. The planner defines an optional input and **does not depend on it**:

- `ModelValueWeight { model_id, v }`: multiplies $c_u$ in $q^\*$ (default $v = 1$).
- `ExogenousDemand { model_id, from_ms, to_ms, units_p50, units_sigma, source }`: added to the
  usage-based forecast, $\hat D = \hat D_{\text{usage}} + \hat D_{\text{exo}}$, variances summed.
  Sessions tagged `scheduled:<campaign>` are removed from the baseline so the same demand is not
  counted twice.

- `ExogenousDemand` also carries `kind`: `mandatory` (the model is required, such as a planned adversarial review on a named model) or `discretionary`. Only `mandatory` enters the floor ([Mandatory demand](#mas-surplus)); a campaign's `units_p50` and `units_sigma` come from the aggregate of the [estimator](#mas-burn) when it was not given.

Absent inputs mean $v = 1$ and $\hat D_{\text{exo}} = 0$, which is the behavior without them.
A campaign registered by an operator (a scheduled `ah review codebase` run) uses the same record.

<a id="mas-controls"></a>

#### Operator controls and autonomy

Serves: MAS-AREQ1, MAS-AREQ2, MAS-AREQ3, MAS-AREQ5.

```toml
[credentials.capacity-planner]
# off: no plan. advise: compute and show "would hold", change nothing.
# enforce: apply holds. Default: enforce (operator, 2026-11-14, OD-16).
mode = "enforce"
quantile = 0.9            # overrides the derived q*; omit to derive it
scarce-pool-max = 2
min-confidence = 0.3      # below this a model is advisory even in enforce mode
max-hold-fraction = 0.8   # total hold of a model never exceeds this share of the pool's capacity
planner-owner = ""        # device or proxy host that plans, when there is no server
plan-valid-for = "30m"
stale-grace = "6h"

[credentials.capacity-planner.models."orion-max"]
value-weight = 1.0
mode = "enforce"          # per-model override
pin-hold = ["agy:a1"]     # operator-chosen holder, until released
min-hold = 50             # floor in units when the forecast is zero or absent
```

`ah credentials reserve [--model M]` shows the plan; `--release M` drops it until the next
checkpoint; `--hold ACCOUNT:UNITS --until TIME` sets a manual hold. Because the plan changes the
spend pattern, `mode` rides the same autonomy dial as the reset planner
([Credential-Automation.md](Credential-Automation.md)): `enforce` by default (operator, 2026-11-14, OD-16); `advise` shows the recommendation ("hold 210 on `agy:a1` for `orion-max`") and changes nothing. _Decided 2026-11-14 (OD-32):_ banked-reset reads and claims have their own switches in [Banked reset credits](#mas-reset-credits) (`[credentials.reset-credits]`): reads `off` by default, claims `advise` until the supervised first claim has been recorded, then `enforce`.

The new mechanisms have their own switches, each defaulting to `enforce` (operator, 2026-11-14,
OD-16) and each with `advise` (compute, show, change nothing) and `off`. The two exceptions are Codex
entitlement, which stays `advise` until its plan structure is probed (OD-4, OD-22), and reset
claims, which stay `advise` until the first supervised claim is recorded (OD-32):

```toml
[credentials.admission]
five-hour-gate = "enforce" # off | advise | enforce; default enforce (OD-16)
safety-margin = 0.15          # mu
burn-quantile = 0.9
telemetry-max-age = "15m"
hard-cap = 2 # the no-telemetry fallback only (OD-10; an account with no binding window takes max-concurrent-per-account instead, OD-40): with telemetry the admission stage determines the dynamic cap and no fixed ceiling applies. A fixed cap of 2 starves the expiry ordering (EWS6), so the fleet configures 25 (`[credentials.selection] max-concurrent-per-account`, operator, 2026-11-15) until admission ships
reopen-band = 0.05            # h
queue-max-wait = "30m"
max-total-deferral = "5h30m"
queue-max-depth = 1000        # waiting set; beyond it a request is handed back as deferred

[credentials.burn-estimator]
features = "project" # off | project | description (task-description words; processing is set by configuration, OD-6)
table-bits = 15

[credentials.depletion]
horizon = "2d"                # default target; per-agent and per-account overrides below
overdue-weight = 20
overdue-saturation = "24h"
pace-weight = 2
pace-deadband = 0.15
sustained-overdue-after = "12h"
announced-resets = []         # provider-wide reset instants the operator knows

[credentials.depletion.accounts."agy:a1"]
horizon = "4d"

[credentials.capacity-advisor]
stage = "off"                 # off | signals | recommend
```

`ah credentials admission [--account A]` shows each account's load, the live burn and the queue;
`ah credentials depletion` shows the target, attainable and projected depletion times per account.
<a id="mas-safety"></a>

#### Threat and safety

- Metadata only: counts, model ids, account ids, times. The planner reads no credential, no prompt
  and no response body, and runs where the limit store already runs.
- The plan cannot reveal per-account usage across tenants ([Cross-tenant safety](#mas-placement)).
- It cannot widen a session's reach: holds only reorder or fall back inside the set the hard
  exclusions and the repository policy leave (RAR-AREQ1-4).
- Every decision names its reason (`SelectionReason`) and plan epoch and is logged as an audit
  event, so a surprising routing can be explained after the fact.
- A wrong forecast costs capacity, not correctness: the worst cases are an idle hold (bounded by
  `max-hold-fraction`) and a breach that falls back to current behavior.
- Admission and the horizon read the same metadata and bind new sessions only; the worst cases are
  an unnecessary wait or override (bounded by `queue-max-wait` and `max-total-deferral`, never a
  refusal of an interactive launch) and a breach that the cap would also have allowed.
- The estimator's description features are processed as the operator configures (OD-6: hashing with an organization key is the default form and not a requirement, and any model, local or external, may read the text when configured) on the device that holds the text, only the predicted numbers reach a proxy host, the label rows (counts and numbers) reach
  only the organization's planner owner and are deleted after 90 days, and a forged `burn_hint` is
  bounded below
  ([Placement](#mas-placement)); a hostile observation is bounded by `MAS-INV10`.

<a id="mas-register"></a>

#### Design element register

Every mechanism is a hypothesis. Each record names the requirement it serves, why it should work,
the validation (`SEL-T-*` tests of the [test strategy](Account-Selection-Test-Strategy.md) and the
[experiments](#mas-experiments) `X1`..`X12`; the proposed banked-reset records `E25`..`E27` and experiment `X13` are in [Banked reset credits](#mas-reset-credits); the proposed expiry-ordering record `E28`, invariant `MAS-INV28` and experiment `X14` are in [Expiry-weighted ordering](#mas-expiry)), the acceptance threshold or decision rule, and the
fallback if it fails. A fallback is always the neutral behavior of `MAS-INV4`: the mechanism
contributes nothing and the current `Auto` decides.

- **E1 — Model-access map and its source precedence** ([map](#mas-access-map)).
  _Serves_ AREQ1, AREQ4. _Hypothesis_: five sources in a fixed strength order recover which
  accounts reach a model without spending quota, and an `unknown` or stale denial is harmless
  because it is never an exclusion when it would leave no candidate. _Validation_: SEL-T-414,
  SEL-T-415, SEL-T-701. _Threshold_: precedence table exact; zero launches left without an account
  by a stale denial. _Fallback_: no `granted` account gives plain `Auto`. _Research 2026-10-25_:
  source 2 needs a denial classifier that does not exist (C3), `access` needs an `access_basis` (C2),
  and per-model limit windows (source 3) are the common driver of scarcity, not the catalog.
- **E2 — Seasonal lognormal demand forecast with backtested spread** ([forecast](#mas-forecast)).
  _Serves_ AREQ1. _Hypothesis_: hourly buckets with a weekly shape and a lognormal cumulative
  demand give a usable upper quantile at 1 to 7 day horizons. _Validation_: SEL-T-306, SEL-T-307,
  experiment X2. _Threshold_: coverage of $Q_{0.9}$ within 5 points of 0.9 over the backtest, pinball
  loss no worse than the empirical-quantile alternative by more than 5%. _Fallback_: the empirical
  block-resample quantile; failing both, no plan for the model.
- **E3 — Newsvendor service quantile $q^\*$** ([objective](#mas-reserve)). _Serves_ AREQ1.
  _Hypothesis_: the cost ratio of unmet demand to idle hold fixes $q$ better than a constant.
  _Validation_: SEL-T-413, X3. _Threshold_: the derived $q^\*$ beats the fixed 0.9 on expected cost
  in simulation, or the constant is kept. _Fallback_: the operator's `quantile`, default 0.9.
- **E4 — Pool-level floor placed on the latest-reset account first** ([placement](#mas-reserve)).
  _Serves_ AREQ1, AREQ3. _Hypothesis_: holding the quota forfeited last leaves earlier-resetting
  quota free to deplete, so waste falls without losing reachability. _Validation_: SEL-T-401,
  SEL-T-409, SEL-T-416, SEL-T-417, X3. _Threshold_: reachability over the whole window (every
  checkpoint at once) at least $q - 0.02$ and waste no worse than the spread alternative by more than 2 points. _Fallback_:
  spread proportionally to capacity, then a per-account floor.
- **E5 — Hold change threshold (5%) and holder hysteresis band (1.5 draws)**
  ([release](#mas-reserve), [rules](#mas-integration)). _Serves_ AREQ1, AREQ4. _Hypothesis_: a
  deadband stops holder/non-holder flapping on a steady trace at a small cost in reserve accuracy.
  _Validation_: SEL-T-408, SEL-T-410, X5. _Threshold_: at most 2 transitions per account per window
  plus 1 per checkpoint on steady traces. _Fallback_: widen the band to 2 draws.
- **E6 — Mandatory/discretionary split, projected surplus and premature-depletion ledger**
  ([surplus](#mas-surplus)). _Serves_ AREQ1, AREQ3. _Hypothesis_: planned work plus the historical
  mandatory share is a better floor input than one share applied to all history, and a ledger of
  cut-off weeks corrects a systematically low forecast. _Validation_: SEL-T-301..SEL-T-304,
  SEL-T-310, SEL-T-311. _Threshold_: surplus worked examples exact; with a ledger, model outage
  probability within the AREQ1 bound on traces with a planted under-forecast. _Fallback_: $\theta_M Q_q$
  only (the base floor).
- **E7 — Hashed linear quantile estimator of burn and total** ([estimator](#mas-burn)).
  _Serves_ AREQ2, AREQ3. _Hypothesis_: a $2^{15}$-bucket model on description words and
  project/agent/model features predicts the 0.9 quantile of burn within the calibration band after
  about 100 sessions, and the total only weakly. _Validation_: SEL-T-201..SEL-T-217, X1, X9.
  _Threshold_: burn 0.9-head coverage in $[0.85, 0.95]$ and pinball skill over the stratum prior
  at least 0.2 on workloads where classes explain at least 60% of the log variance; total
  coverage in $[0.85, 0.95]$ and skill at least 0; budgets 1 MiB, 50 microseconds per prediction at
  600 features. _Fallback_: the per-project exponentially weighted stratum (rung 2), then the
  agent pool, then the catalog default, then the concurrency cap.
- **E8 — Progress and live-burn refinement** ([progress](#mas-burn)). _Serves_ AREQ2.
  _Hypothesis_: observing a session's own rate for 30 minutes beats the launch-time prediction, and
  a session that outlives its median keeps going. _Validation_: SEL-T-209, SEL-T-210, SEL-T-116.
  _Threshold_: breach rate with refinement not above that without, in every family of the
  catalog. _Fallback_: the launch-time upper quantile for the whole session.
- **E9 — Admission formula** ([admission](#mas-admission)). _Serves_ AREQ2. _Hypothesis_:
  $\sum E_i + E_c + \delta T \le (1-\mu) R_{\text{eff}}$ with 0.9 burn quantiles bounds the breach
  rate by $\beta$ at a margin $\mu$ near 0.15 and admits at least 90% of the load a clairvoyant
  gate would. _Validation_: SEL-T-101..SEL-T-106, SEL-T-109, SEL-T-115..SEL-T-118, X4.
  _Threshold_: breach $\le \beta = 2\%$ calibrated; ceilings at 3x and 10x error as in the strategy;
  throughput at least 0.9 of the clairvoyant gate. _Fallback_: `Unavailable`, the concurrency cap.
  _Research 2026-10-25_: subscription windows give percentages only, so $\hat C_5$ must be calibrated
  per `(account, model class, mode)` (C4); several providers bind on a daily or per-minute window or
  have no five-hour window (C5), which makes `Unavailable` the common case until generalized.
  _Operator ruling 2026-11-15, via the campaign manager_: until such a calibration exists a
  percent-only window is gated with $\hat C_5 = 100$ (points), not `Unavailable`.
- **E10 — Gate hysteresis (closed state, 5% band)** ([admission](#mas-admission)). _Serves_ AREQ2,
  AREQ4. _Hypothesis_: a sticky denial damps admit/deny flapping under noisy telemetry. _Validation_:
  SEL-T-107, SEL-T-119, SEL-T-122, X5. _Threshold_: at most 4 admit/deny flips per hour per account
  at 10% multiplicative noise, with at most 3% of capacity left idle by it; no request waits
  because of the closed state alone on an idle account. _Fallback_: no state (the pure threshold).
- **E11 — Interactive offer/warn and scheduled queue** ([admission](#mas-admission)). _Serves_
  AREQ4, AREQ2. _Hypothesis_: offering a passing account, then a warning, never strands the
  operator; a bounded queue with backfill never starves. _Validation_: SEL-T-110..SEL-T-114,
  SEL-T-621, SEL-T-623, X7. _Threshold_: AREQ4's measures; p95 queue wait under 0.8 load at most the
  smaller of `queue-max-wait` and the eta, plus 60 s; mandatory scheduled work waits no longer
  under saturating discretionary load than without it, plus 60 s. _Fallback_: launch on the
  lowest-load account with `five_hour_override`.
- **E12 — Depletion horizon with achievable relaxation** ([horizon](#mas-horizon)). _Serves_
  AREQ3. _Hypothesis_: a 2-day horizon in the pressure term, relaxed to the achievable horizon,
  drains faster than the full window without extra breaches. _Validation_: SEL-T-501..SEL-T-503,
  SEL-T-511..SEL-T-514, X6. _Threshold_: waste within 3 points of the offline optimum with
  breach rate unchanged. _Fallback_: the full-window pressure (shipped behavior). _Research
  2026-10-25_: the window length and the reset rule differ by provider (Claude weekly at a fixed
  account time, Codex weekly from the first request after a reset), so $W_a$ and $\tau_a$ come from
  the observation, never from the plan (S4).
- **E13 — Overdue boost shape and cap** ([horizon](#mas-horizon)). _Serves_ AREQ3. _Hypothesis_: a
  linear boost saturating at 24 h pulls overdue accounts in without beating the gate. _Validation_:
  SEL-T-504, SEL-T-505, SEL-T-511, X6. _Threshold_: overdue accounts drawn down within 1.5 times
  the optimum; zero admissions beyond the gate. _Fallback_: weight 0.
- **E14 — Pace-priority function** ([horizon](#mas-horizon)). _Serves_ AREQ3. _Hypothesis_: a
  smoothed, deadbanded rate ratio lifts accounts behind schedule without oscillation. _Validation_:
  SEL-T-506, SEL-T-507, X6. _Threshold_: Jain's fairness index of spread among equally-situated
  accounts at least 0.98, and no oscillation (no sign change of $P_a$ faster than the smoothing).
  _Fallback_: weight 0.
- **E15 — Mass-reset and banked-token handling** ([horizon](#mas-horizon)). _Serves_ AREQ3.
  _Hypothesis_: anchoring the deadline to the latest reset event avoids a false overdue state, and
  a capped deadline at an announced reset avoids wasted tokens. _Validation_: SEL-T-503,
  SEL-T-508, SEL-T-509, X10. _Threshold_: zero false overdue accounts after an off-schedule reset;
  no token cashed below the stated benefit. _Fallback_: ignore announced resets and tokens.
  _Research 2026-10-25_: no provider documents an announced reset (question 23), so that rule has no
  real input today; a Claude token is not headlessly redeemable (documented) and a Codex one is
  redeemable by an API call that Agent Harbor does not read or make yet (S4, S5).
- **E16 — Planner-owner placement and policy classes** ([placement](#mas-placement)). _Serves_
  AREQ1, CON1. _Hypothesis_: one owner of the limits store avoids two planners drawing the same
  account, and planning the policy classes jointly keeps one class from spending another's holds
  on a shared account. _Validation_: SEL-T-411, SEL-T-412, SEL-T-620, SEL-T-624, SEL-T-625. _Threshold_: overshoot of the
  floor at most the margin $m$; overshoot of the 5-hour budget at most $(n_{\text{sel}}-1)\,\hat E_{0.9}$ between sites that see each other, none between sites that do not; a plan of a superseded term is never applied. _Fallback_: each site plans for itself,
  claimed per site only.
- **E17 — Capture-session hints: `model`, `launch_class`, `burn_hint`, `deferral_age_ms`**
  ([placement](#mas-placement)). _Serves_ CON1, AREQ2, AREQ4. _Hypothesis_: three optional fields
  let the proxy decide as the local launcher does. _Validation_: SEL-T-112, SEL-T-606, SEL-T-708.
  _Threshold_: parity test passes on every fixture; a hint can lower the proxy's 0.9 burn by no
  more than a factor 5; a proxy that does not advertise the fields never receives them. _Fallback_: fields absent means the proxy's own estimate and the interactive
  class. _Research 2026-10-25_: confirmed that the request is closed and that no advertisement exists
  today (questions 14, 25, 27, S7).
- **E18 — Advisor stage 1: signals and diagnosis** ([advisor](#mas-advisor)). _Serves_ AREQ5.
  _Validation_: SEL-T-801..SEL-T-804, SEL-T-808, X8. _Threshold_: precision and recall at least 0.9
  on labeled synthetic fleets; stable (no flip under noise within the deadband). _Fallback_: report
  the raw signals without a diagnosis.
- **E19 — Advisor stage 2: lever cost models and counterfactual replay** ([advisor](#mas-advisor)).
  _Serves_ AREQ5. _Validation_: SEL-T-805..SEL-T-807, X8. _Threshold_: the replay's predicted wait
  and waste change within 20% of the simulated outcome of applying the lever, and no recommendation
  inside the replay noise. _Fallback_: stage 1 only.
- **E20 — The fail-safe cap when the gate is available** ([admission](#mas-admission)).
  _Serves_ AREQ2. _Hypothesis_: the configured `max-concurrent-per-account` bounds the damage of a
  wrong estimate. _Validation_: SEL-T-116, SEL-T-106. _Threshold_: at 10x under-estimation the
  fail-safe cap cuts the breach rate by at least a third against no cap (`MAS-AREQ2`).
  _Fallback_: a lower configured cap, down to the shipped cap of 2.

- **E21 — Entitlement fact, per-provider signal contract and plan catalog**
  ([entitlement](#mas-entitlement)). _Serves_ AREQ6, CON2. _Hypothesis_: the plan label alone,
  read from each provider's existing credential or usage surface and looked up in a versioned
  data catalog, classifies an account's grant of an agent and a model correctly for listed plans,
  and a label the catalog does not list is `unknown`, never `entitled`. _Validation_: SEL-T-420,
  SEL-T-421, SEL-T-422, SEL-T-716, experiment X12. _Threshold_: lookup table exact; zero `entitled`
  from an unlisted label; zero claim-body, token or identifier in any log, row or answer. _Fallback_:
  a provider whose signal is unverified stays in `advise`; its accounts are `not_gated`.
  _Research 2026-10-25_: the signal order of the contract is reversed for ChatGPT and improved for
  Claude, and the fact is per source (C1); labels are normalized (S2); the xAI and agy rows stay
  unverified; the catalog fixture's `free` row is contradicted (S1).
- **E22 — Fail-closed state function with bounded staleness ($A$ = 24 h, $G$ = 48 h, re-read 6 h)**
  ([state](#mas-entitlement)). _Serves_ AREQ6, AREQ4. _Hypothesis_: tiered freshness (fresh,
  last-known, unknown) with a re-read before use keeps wrong inclusions after a plan change within
  the detection bound at a small cost in unnecessary exclusions. _Validation_: SEL-T-420, SEL-T-425,
  SEL-T-430, SEL-T-434, experiment X11. _Threshold_: zero selections of a not-entitled account
  beyond $D$ after the signal reflects the change; unnecessary exclusions at most 1% of
  entitled-eligible selections (FM-16). _Fallback_: `advise` mode; the observed-denial path alone.
  _Research 2026-10-25_: with the claim as the only ChatGPT source its age is the access-token lifetime
  (unknown), so neither $D$ nor FM-16 can be shown; the bounds must apply per source with a polled
  source primary (C1).
- **E23 — Interactive escalation: explain, offer, never silent** ([escalation](#mas-entitlement)).
  _Serves_ AREQ6, AREQ4. _Hypothesis_: re-read, then candidate, then a listed offer (confirm,
  name, substitute, wait), with `--account` always available, strands no interactive launch and
  picks nothing silently. _Validation_: SEL-T-426, SEL-T-631, SEL-T-630. _Threshold_: zero silent
  picks of an `unknown` or `not_entitled` account; zero unanswered interactive launches; parity
  of reason kinds at both sites. _Fallback_: the named-account path.
- **E24 — Transition handling and composition with the reserve plan**
  ([transitions](#mas-entitlement)). _Serves_ AREQ6, AREQ1, CON5. _Hypothesis_: removing a
  downgraded account's supply and holds at once, and adding an upgraded account's supply after one
  fresh reading, keeps the reserve honest without moving a running session. _Validation_:
  SEL-T-427, SEL-T-428, SEL-T-429, SEL-T-435. _Threshold_: no hold or pool entry on an account that
  lost the model after the next plan run; `reserve_infeasible` with `supply_lost_entitlement` when
  supply falls below the floor; zero sessions moved by the change alone. _Fallback_: supply from
  `observed_denial` only. _Research 2026-10-25_: a re-bind caused by an entitlement loss needs its own
  lineage reason (`entitlement_lost`, S6); `credits_only` models are not supply (C2).

<a id="mas-expiry"></a>

#### Expiry-weighted ordering (design for `MAS-AREQ7`)

Serves: MAS-AREQ7, with the admission stage (MAS-AREQ2) and MAS-CON3 as its limits.

Everything here is proposed design for [`MAS-AREQ7`](#mas-areq7) and is replaceable. The shipped
`weekly_pressure` term of `SelectionStrategy::Auto` is a bounded soft score that the 5-hour risk
term can outweigh; the operator wants the account nearest its weekly reset to win almost always.
The mechanism is the overdue boost of the depletion horizon ([Depletion horizon and
pace](#mas-horizon), `OD-26`) made exponential and dominant, so that the boost itself yields the
weekly-reset order and no separate reset-ordered band exists.

- **Inputs** are the readings `weekly_pressure` already uses for the account-wide `weekly` window:
  the window start, the reset time and the remaining quota fraction `rf` (metadata only,
  `MAS-CON2`), and the depletion target of the account: `N` days into the window (default 2 days
  of the 7-day weekly window, set per account or per agent by the operator,
  [Depletion horizon and pace](#mas-horizon)).
- **The overdue boost.** Let `o` be the time past the target, `o = max(0, now - (window_start + N
days))`, and `O` the time from the target to the reset. While the account still holds unspent
  quota (`rf` at or above the floor of the overdue boost, 2% as in `SEL-T-504`), the boost is
  `B * (exp(o / τ) - 1) / (exp(O / τ) - 1)`: zero at the target, growing exponentially with `o`,
  and `B` at the reset. It is zero before the target, for an account with no weekly reading, and
  below the floor. For accounts with the same window length and the same `N`, an earlier weekly
  reset means a larger `o` at any instant, so the larger boost goes to the earlier reset: the
  boost alone gives the reset order. `τ` is a time constant. Its default is half a day (`N` 2 days,
  `B` 2500), chosen by the operator on 2026-11-17 because in the `X14` grid it meets measures (b),
  (c) and (d) of `MAS-AREQ7` and misses (a); it is revisited when a better solution lands.
- **Dominant once grown, finite and bounded.** `B` is set, in `PolicyWeights`, above the combined
  spread `S` of every other score term over the admitted candidates (`weekly_pressure`,
  `new_window_bonus`, `five_hour_risk` at the lowest headroom admission accepts, `rotation_jitter`),
  so the boost can outweigh all of them, and does once it exceeds `S`: from
  `o* = τ * ln(1 + (S / B) * (exp(O / τ) - 1))` past the target on. Before `o*` the boost is a soft
  term the others can outweigh (with the defaults and `O` = 5 days, an account 0.01 days overdue has
  a boost of about 0.002). `B` sets the ceiling; `τ` sets how soon the boost dominates. It is finite: `exp` is
  evaluated on `o <= O`, so the boost never exceeds `B` (`MAS-INV10`). This replaces the draft of
  `OD-26` (an overdue boost of 20 that saturates in 24 hours) by the operator's amendment of
  2026-11-14: exponential growth and a scale that dominates the other terms. The `OD-26` row
  itself is not changed here.
- **Only reorders.** The boost ranks the candidates that every earlier stage of `MAS-INV1` admitted
  (hard exclusions, repository policy, entitlement, model access, admission) and adds none
  (`MAS-INV28`). Spill follows the order: when the first candidate is refused by admission or a
  hard cap, the next candidate by score, with its boost, takes the session.
- **Where no boost applies** (no candidate is overdue, or none has a reading), the load fallback
  (step 5 of
  [Remote-LLM-Proxy-Account-Selection.md § Which account a session gets](Remote-LLM-Proxy-Account-Selection.md#which-account-a-session-gets))
  breaks ties among the least-loaded accounts by preference tier, then earliest weekly reset, then
  name, where it broke them by tier and name. This is the fallback ordering and decides only ties.
  Among limited accounts the release comes first (rule 1 of
  [§ Accounts known to be at a limit](#accounts-known-to-be-at-a-limit)).
- **Admission is the dynamic cap.** There is no fixed concurrency ceiling: the operator rejected
  it (2026-11-14: "We don't need such a cap. The admission rules aim to provide a more dynamically
  determined cap. If there is a hard cap, it should be very conservative."). The admission stage
  decides, per account, how many sessions fit; any hard cap is a very conservative fail-safe, and
  the shipped cap of 2 (`[credentials.selection] max-concurrent-per-account`) stays as the fallback
  when there is no telemetry (`MAS-INV4`), except for an account with no binding window, which
  takes the configured cap (`OD-40`; [Availability](#mas-admission)). This design writes no
  ceiling number.
- **The admission window is the binding window.** Admission tests an account against every
  window that can bind it: each window of 24 hours or less the provider reports (the 5-hour
  window, a daily or per-minute one; `OD-5`), as [Five-hour admission](#mas-admission) says. An
  account that has **no 5-hour limit** (a provider with none, and
  some Claude Code plan accounts) has no 5-hour window to test: admission does not invent one, and
  the account's binding window is the weekly one, as `AL48-SEL` already reads it
  ([AL48-SEL](#al48-sel-account-selection-reads-an-absent-5-hour-limit-account-limits-al52)). Such an
  account is still ordered by its weekly reset by the boost above, and its admission test on the
  weekly window is [`MAS-AREQ9`](#mas-areq9).
- **One library, two sites** (`MAS-INV7`, `MAS-CON1`): the local launcher and the proxy host call
  the same ranking entry point. A bound session is never moved (`MAS-CON5`).
- **Configured preferences.** A `[credentials] default-accounts` entry ranks its account first,
  above any score (Remote-LLM-Proxy-Account-Selection.md, step 4); that is the shipped behavior and
  stays available. The operator holds no default accounts (2026-11-14), so a fleet that follows
  `MAS-AREQ7` configures none.

| ID          | Invariant                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | Serves                                  |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------- |
| `MAS-INV28` | **The expiry preference only reorders.** The overdue boost ranks the candidates that every earlier stage of `MAS-INV1` admitted. It never adds a candidate, never lifts an exclusion or an admission refusal, never changes a named, affinity or hint binding, is finite and bounded by `B` (`MAS-INV10`), and is the neutral value (0) with no weekly reading, before the target, or below the floor.                                                                                                                                                                                                                                                                                                                                                                                                  | AREQ7, CON3, INV2, INV4                 |
| `MAS-INV29` | **The hub holds no state that cannot be derived from its database.** Everything the hub decides or remembers for planning, admission and claims (the planner owner and its `(owner, term, epoch)` lineage, the limit book, the admission owner and the opened-session ledger it serializes, the persisted claim idempotency ids, queue reservations) is a row of the database or a pure function of rows. A hub that is stopped, killed or replaced and restarted on the same database reaches the same decisions, so hub availability is database availability; a hub that shares its database with another learns of the other hub's changes through the database's change channel, holds each singleton job (the planner owner, the claim executor) under a database lease, and writes idempotently. | AREQ1, AREQ4, INV14, CON3, OD-13, OD-18 |
| `MAS-INV30` | **Standing is a hard exclusion with a reason, never a quota limit.** An account whose standing is not `active` is removed at stage 1 of `MAS-INV1`; it has no `limited_until`, no reset time and no expiry boost, it is not counted as unspent quota, and every decision that skips it records the standing reason. A standing is cleared only by the provider saying `active` after its `since`, or by the operator.                                                                                                                                                                                                                                                                                                                                                                                   | AREQ8, INV1, INV2, CON3                 |
| `MAS-INV31` | **Which gate tests an account is derived from its readings.** At each decision a candidate is tested as [Weekly-window admission](#mas-weekly-admission) derives it: by the 5-hour gate over every window of 24 hours or less and by the weekly gate on its weekly window, where it reports them, and every gate that applies must admit it; a `present` account with no `rolling_5h` row keeps the 5-hour gate, `Unavailable`; an `absent` or `unknown` account that reports no window of 24 hours or less (read or not; an `unknown` one with a weekly reading) is tested by the weekly gate alone. No mark, flag or list of "verified" accounts is stored; an account whose 5-hour row reappears is gated on it from the next decision.                                                              | AREQ9, INV29, INV4, AL48-SEL            |
| `MAS-INV32` | **Weekly admission only admits or refuses inside stage 2.** It never adds a candidate that an earlier stage excluded (`MAS-INV2`), never lifts a refusal of a later stage, is never overridden by the expiry boost (`MAS-INV28`), and applies the outcome of `OD-25` when it refuses every candidate.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | AREQ9, INV2, INV28, CON3                |

- **E28 — Exponential overdue boost** ([design](#mas-expiry)). _Serves_ AREQ7. _Hypothesis_: an
  overdue boost that grows exponentially with the time past the depletion target, on a scale that
  dominates the other score terms, moves new bindings to the accounts nearest their weekly reset
  without more 5-hour limit events, because admission is unchanged and the boost never admits.
  _Validation_: SEL-T-515 to SEL-T-523, `SEL-P-S31`, `SEL-P-L22`, `X14`. _Threshold_: the four
  measures of `MAS-AREQ7` (`FM-23` is reported beside them). _Fallback_: the boost contributes nothing (the neutral value
  of `MAS-INV4`) and the current `Auto` decides, with the load-fallback tie-break above.

- **E29 — Weekly-window admission** ([design](#mas-weekly-admission)). _Serves_ AREQ9. _Hypothesis_:
  admitting a session on an account with no 5-hour limit only when its remaining weekly quota, less
  a reserve, covers the expected consumption of its live sessions and the new one up to their end or
  the reset lets such an account carry more sessions than the cap of 2, so the expiry ordering can
  use it, without sessions being cut off by the weekly limit. _Validation_: SEL-T-126 to SEL-T-132,
  `SEL-T-134`, `SEL-P-S32`, `SEL-P-L24`, `X15`. _Threshold_: the measures of `MAS-AREQ9` (`OD-36`).
  _Fallback_: the shipped behavior, the cap of 2 for an `absent` account (AL48-SEL row 3).

**Experiment `X14`** (same rules as [Experiments](#mas-experiments)): replay the recorded weekly
series of 2026-11-02 onward (about 33 accounts, proxy-hosted sessions) through the simulator with
and without the boost, over `N` in 1 to 3 days and `τ` in 0.5 to 2 days, and report the measures
(a), (b) and (d) of `MAS-AREQ7` and `FM-23`. The proxy's Prometheus keeps 15 days, so the series must
be exported to the fixture store before the earliest of them ages out (2026-11-17). The shipped `τ`
of half a day is the grid point the operator chose from it on 2026-11-17 ([design](#mas-expiry)).

**Experiment `X15`** (same rules as [Experiments](#mas-experiments); for `MAS-AREQ9`): replay the
recorded series through the simulator with the weekly gate for the accounts whose 5-hour state is
`absent`, with the fail-safe cap for them at 25, 50 and 100 and the reserve `R0` at 5%, 10% and 20%, and
report the measures of `MAS-AREQ9`, the interrupted sessions per account-week at a weekly limit, and
the measures (a), (b), (d) of `MAS-AREQ7`, against the baseline of `MAS-AREQ9` at the same cap. The
recorded series carries no 5-hour marker, so the replay treats an account as having no 5-hour
limit when it has no usable `rolling_5h` reading (the replay fits no 5-hour rate to it and gives
it no `rolling_5h` row): its derived 5-hour state is then `unknown` with no window of 24 hours or
less, which the weekly gate decides exactly as an `absent` one (`MAS-INV31`). The fail-safe cap is
the agent's one configured `max-concurrent-per-account` (`OD-40`), so the 5-hour-limited accounts
of the replay take it too. Measure (b) counts every new session bound to such an account that ended, or was
interrupted at a weekly limit, within the series. A session still live when the series ends is
censored: it is left out of (b) and counted, and the report gives (b) twice, with the censored
sessions counted as ending before the limit and as interrupted, as its upper and lower bounds; the
measure passes on the lower bound. Measure (c) is checked
against the rule computed independently of the library from each candidate's reading. The live evidence comes first: which accounts report no
5-hour window, since when, and how their live session count exceeds the configured cap of 25 (the
proxy's Prometheus keeps 15 days).

<a id="mas-weekly-admission"></a>

#### Weekly-window admission (design for `MAS-AREQ9`)

Serves: MAS-AREQ9, with the admission stage (MAS-AREQ2), the expiry ordering (MAS-AREQ7), MAS-INV2
and MAS-CON3 as its limits.

Everything here is proposed design for [`MAS-AREQ9`](#mas-areq9) and is replaceable. The 5-hour gate
of [Five-hour admission](#mas-admission) answers "does this session fit in the window that binds the
account without stalling it"; for an account with no 5-hour limit the window that binds is the
weekly one, and the same question is asked of it, with a horizon of days instead of hours.

- **Which window gates, derived.** For each candidate and at each decision the gating window is read
  from its readings. An account that reports a window of 24 hours or less, read or not (`present`;
  `unknown` with one; `absent` with one other than the superseded `rolling_5h` row): each such
  window, by the 5-hour gate of [Five-hour admission](#mas-admission) (`OD-5`), and its weekly
  window, by the weekly gate. Both must admit. _Proposed:_ the load is the larger of the two, and a
  weekly window without a usable reading adds no gate. A reported short window that is unread, or a
  `present` account with no `rolling_5h` row, makes the 5-hour gate `Unavailable`, at the shipped
  cap; a usable weekly reading must then admit the session as well.
  `absent` with no such window, and `unknown` with no such window (no `rolling_5h` row) but a weekly
  reading: the weekly window, by the
  weekly gate (a stale weekly reading makes it `Unavailable`, at the shipped cap). `unknown` with no
  reading of any window: the 5-hour gate, `Unavailable { NoReading }`, at the shipped cap. The `absent` state needs a 5-hour
  marker, which only a usage body passing the proxy writes; an account seen only through response
  headers that report no 5-hour window derives `unknown`, so in practice a verified account is often
  `unknown` with a fresh weekly reading. The interim rule (`OD-40`) let such an account, with no
  window of 24 hours or less and a fresh weekly reading, take the configured cap, and held every other
  account at the shipped cap; the weekly gate decides exactly those accounts, with the test
  `MAS-AREQ9` asks for, and keeps the shipped cap whenever it is `Unavailable`, so it is never looser
  than the interim rule and needs no stored mark. An
  `unknown` account whose 5-hour window is merely unreported is held by the weekly test plus the cap of
  25 the interim rule already gave it. There is no stored "verified" flag and no operator list of such
  accounts: the choice is a function of the telemetry the proxy and the hub already hold, recomputed at
  every decision (`MAS-INV31`, `MAS-INV29`). In the library the account's 5-hour state travels with its
  gate input and `gating_window` derives the windows from the two; a decision records each window
  that gated it (`five_hour`, `weekly` or both), which of them refused, and the derived 5-hour state
  beside it, so a reader can tell an `absent` account from an `unknown` one.
- **The rule.** Let `Ĉ_w` be the weekly capacity in the unit of the weekly row (a percent-only row
  has `Ĉ_w = 100`, as in the 5-hour gate), `rf` its remaining fraction, `R` the weekly reserve at
  this moment (`OD-37`: `R = R(T_r)`, which tapers to 0 before the reset), `T_r` the time to the weekly reset, and for a session `i` (live, or the candidate `c`)
  `b_i` its expected consumption per hour, in the weekly row's unit
  ([estimator units](#mas-burn)), from the session-burn estimator ladder (rungs 1 to 4, the
  rung-4 default always present once the agent is known) at the quantile of the 5-hour gate's burn
  (`X4`) and `d_i` its expected remaining duration (`OD-39`). The candidate is admitted when
  `Ĉ_w * rf - R >= Σ_live b_i * min(d_i, T_r) + b_c * min(d_c, T_r)`: the quota that the sessions are
  expected to use before they end or before the reset, whichever is first, must be there now. A
  session that outlives the reset sees a fresh window, so consumption after the reset is not counted.
  This makes the rule generous near the reset (the quota would be lost: `MAS-AREQ7`) and strict early
  in the week. `Ĉ_w · rf` is the observed remainder of the newest usable weekly reading after the
  reading hygiene of [Five-hour admission](#mas-admission); unlike the 5-hour gate's `R_eff` no live
  burn is subtracted for the reading's age, which the staleness bound of `OD-41` keeps small against
  a weekly window. A weekly window whose reset has passed reads as a fresh window
  (`Ĉ_w` less the units served since the reset, `T_r` the window's length). Comparisons carry the
  relative tolerance of `10^-9` in favor of admission, and a budget `Ĉ_w · rf - R` of 0 or less
  refuses. The gate's load is the projected consumption over that budget. The rule has no
  hysteresis: it neither reads nor writes the 5-hour gate's closed state. A candidate the weekly gate
  refuses waits, as a scheduled launch, until the first minute at which the rule would admit it if
  the live sessions kept their burn until their expected end (the reset bounds the wait), with cause
  `weekly_admission`.

  _Worked case_ (invented account `acct-w`, percent-only weekly row, so `Ĉ_w = 100`): 66% used, so
  `Ĉ_w · rf = 34`; 27 hours to the reset, so `taper = (27 - 6) / (48 - 6) = 0.5`; three live sessions
  `(b_i, d_i)` = `(1.0/h, 4 h)`, `(0.5/h, 10 h)`, `(0.25/h, 26 h)`, so `F = 1.75` and
  `R = 0.5 · max(10, 1.75) = 5`; they count `4 + 5 + 6.5 = 15.5`. The candidate burns `0.5/h` and is
  expected to run 48 hours, past the reset, so it counts `0.5 · 27 = 13.5`, not 24. Projected
  `15.5 + 13.5 = 29` against a budget of `34 - 5 = 29`: admitted at equality. At 67% used the budget
  is 28: refused, load `29/28`. A row that reports counts (1 000 units, 340 left, every burn ten times
  larger) decides the same at the same load. With the same 34 points left and no live session, such
  candidates are admitted one at 72 hours to the reset (`24/24`), two at 27 hours, five at 12 hours
  and 22 at 3 hours: the nearer the reset, the more the same quota admits.

- **The cap is a fail-safe.** `[credentials.selection] max-concurrent-per-account` still bounds
  an account, an `absent` one as any other: the operator decided on 2026-11-17 (`OD-40`) that it gets
  the same cap as the rest, 25 on the fleet, which `X15` may revisit. The weekly gate, not the cap,
  limits it while the gate is available, and the shipped cap of 2 applies while it is `Unavailable`
  (weekly reading older than the staleness of `OD-41`, no weekly reading, no capacity for it, an
  unusable quantity or setting, or no estimator level): the smaller of the configured cap and 2. A
  weekly decision, admitted or refused, takes the configured cap, as a 5-hour one does. This takes up row 3
  of the [AL48-SEL decisions](#al48-sel-decisions): its trigger, a measurement of how many
  concurrent sessions a verified account's weekly share sustains, is `X15`.
- **Composition.** The weekly gate is stage 2 of `MAS-INV1` for every candidate it gates, beside the
  5-hour gate where both apply (a wait then ends when both admit); the stages before it and after it
  are unchanged. The boost only reorders what it admitted (`MAS-INV28`), an `absent` account is
  ordered by its weekly reset like any other, and a refusal spills to the next candidate or, when
  every candidate is refused, takes the outcome that `OD-25` gives the 5-hour gate (an interactive
  launch proceeds with a warning, a scheduled one waits, the proxy answers
  `409 remote_proxy_admission_deferred`).
- **Estimator.** The 5-hour gate uses the burn rate; the weekly gate multiplies it by the expected
  duration, so it needs the same per-session rate plus a duration. The duration is the part the
  ladder lacks today (`OD-39`): candidates are the recorded durations of finished sessions by
  agent and project, the planner's campaign length where the launch is a campaign slot, and a
  default. The default is **2 hours** (`DEFAULT_SESSION_DURATION_MS`, replaceable, tuned by `X15`):
  no per-session durations are recorded in the fixtures, but the EWS2 export of the proxy's series
  (2026-11-02 onward) has every account's live-session count at 5-minute steps, 25 700
  session-hours against 16 622 net session starts, so by Little's law the mean session lasts at most
  1.55 hours (net starts undercount starts); 2 hours is above that bound and at the top of the
  simulator's range of mean session lengths, and a longer duration errs strict. It stands in for the
  `p80` of `OD-39` until the estimator supplies one. A live session whose remaining duration is
  unknown counts the default too, and one refined from its launch forecast keeps the forecast's
  whole duration (its age is not subtracted, which errs strict). Until a measured rung exists the
  burn is the rung-4 default of [the estimator](#mas-burn) computed over the weekly window,
  `b_def = (1 - μ) Ĉ_w / (W_w · n_cap)` in the weekly row's units (`n_cap` sessions running the whole
  week spend `1 - μ` of it), as the 5-hour gate's is over the 5-hour window.
- **Observation.** `ah credentials status` prints the gating window and the headroom used; the
  exporter counts admissions and refusals by `window="five_hour"|"weekly"` and
  interrupted sessions at a weekly limit. The proxy host keeps each account's latest admission
  decision in its store (`account-admissions.json`): the record of the decision the gate returned
  for the first slot of an opening (the gating window, the outcome, for a refusal its reason,
  `over_budget`, `no_budget` or for the 5-hour gate `closed`, the live sessions counted, the load
  and threshold, the headroom, the projected consumption and, for the weekly gate, `Ĉ_w`, the
  remaining quota, the reserve and `T_r`). The headroom is the budget the gate tested against:
  `Ĉ_w · r_f − R(T_r)` for the weekly gate and `(1 − μ) R_eff` of the binding window for the
  5-hour gate. Every number is copied from the gate's decision, so a status surface shows what the
  gate decided and evaluates nothing again (`MAS-CON1`); `ah credentials status` on that host reads
  the file (`specs/CLI/credentials.md`). The WebUI shows the same record once it reaches the hub,
  which no wire field carries yet. The wire is proposed, pending the operator, in the shape of
  Option A of EWS10: an optional `admissions` member of the observations batch, accepted from a
  proxy credential only, the newest `at_ms` per account winning, kept in a hub table (SQLite and
  Postgres) and served as `latest_admission` on `AccountLimits` (milestone EWS13). The exporter's family is
  `admission_decisions_total{agent,decision,cause,window}`, with `window="none"` for a decision
  about no one account's gate, and the interrupted sessions are
  `account_weekly_limit_interrupted_sessions_total` (`specs/Remote-LLM-Proxy.md` § Selection and
  admission counters).

**`MAS-AREQ9` decisions (`OD-37` and `OD-40` decided by the operator on 2026-11-17; the other rows
proposed — pending operator).** A table of its own, not rows of the MAS
operator decisions table, numbered after it. The operator approved the requirement on 2026-11-17;
approving a row as written is enough and an override names the row. Until `OD-36` is approved the
measure numbers are proposals; `OD-37` and `OD-40` are decided (rows below).

<a id="mas-areq9-decisions"></a>

| Row   | Decision                                          | Recommended default (proposed — pending operator)                                                                                                                                                                                                                                                                                                                                                              | Why                                                                                                                                                                                                                                                                                                                                                                                                                               |
| ----- | ------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| OD-36 | The measure numbers of `MAS-AREQ9`                | Interrupted sessions at most half the baseline per account-week; at least 95% of admitted sessions end before the weekly limit; zero refuse-all bindings with headroom                                                                                                                                                                                                                                         | `X15` measures the baseline (`MAS-AREQ9` _Baseline_) and the grid. At the shipped point (cap 25, `R0` 10%) the interrupted sessions are 0.036 of the baseline's, 0.999 of the sessions end before the weekly limit and 0 of 3 607 refuse-all decisions had headroom, so all three proposed numbers hold there; caps 50 and 100 do worse on every measure, so `OD-40` (25) stands. The operator fixes the numbers on these figures |
| OD-37 | The weekly reserve `R`                            | **Decided by the operator on 2026-11-17, as a rule.** `R(T_r) = R0 · taper(T_r)`, with `R0` = 10% of the weekly capacity; `taper` = 1 while more than 48 h remain to the weekly reset, falling linearly to 0 at 6 h before it, and 0 from then on. The floor of one hour of the account's observed live burn applies only while `R(T_r) > 0`, so it reaches 0 too. 48 h and 6 h are proposals, tuned by `X15`. | The reserve is a margin for estimator error and for sessions that run longer than expected, but the quota unspent at the weekly reset is the loss this campaign exists to remove, so the reserve must not be a reason to leave quota unspent near the reset (below).                                                                                                                                                              |
| OD-38 | Does the gate also read the plan tier             | No: the 5-hour state read from the telemetry decides; the plan tier is shown, never decisive                                                                                                                                                                                                                                                                                                                   | The tier field can be wrong or stale (`MAS-AREQ6` reads it for entitlement); an absent 5-hour row is direct evidence                                                                                                                                                                                                                                                                                                              |
| OD-39 | What "complete a session" means for the estimator | A session completes when it ends before its account's weekly limit; its expected duration is the estimator's p80 for the agent and project, the campaign slot length when known                                                                                                                                                                                                                                | The operator's risk is that none completes before the weekly limit; a session that ends at the limit is interrupted                                                                                                                                                                                                                                                                                                               |
| OD-40 | The fail-safe cap for an `absent` account         | **Decided by the operator on 2026-11-17: 25, the same as the cap of a 5-hour-limited account of the same agent** (`max-concurrent-per-account`, 25 on the fleet). Revisited only if `X15` shows a reason.                                                                                                                                                                                                      | The operator had said these accounts should have a higher cap "if anything" and chose 25 on 2026-11-17; the weekly gate, not the cap, is meant to limit them.                                                                                                                                                                                                                                                                     |
| OD-41 | Staleness of the weekly reading for the gate      | The `telemetry-max-age` of the 5-hour gate (15 minutes): an older weekly reading makes the gate `Unavailable` for that decision and the cap of 2 applies; the reading refreshes when the account serves                                                                                                                                                                                                        | The proxy refreshes a reading only with served responses; the weekly window moves slowly, so a longer age is the first candidate for `X15`                                                                                                                                                                                                                                                                                        |

**The weekly reserve tapers (`OD-37`, decided by the operator on 2026-11-17).** The reserve `R` in the weekly rule is not constant: `R(T_r) = R0 · taper(T_r)`, with `R0` = 10% of the weekly capacity, `taper` = 1 above 48 h to the reset, linear down to 0 at 6 h before the reset, and 0 from then on; the floor of one hour of observed live burn applies only while `R(T_r) > 0`, so it tapers too. Exactly:
`R(T_r) = taper(T_r) · max(R0, F)`, with `F = Σ_live b_i · 1 h` over the live sessions whose expected
remaining duration is above 0, `taper(T_r) = 1` for `T_r ≥ 48 h`, `(T_r - 6 h) / (48 h - 6 h)` between,
and `0` for `T_r ≤ 6 h`. It is `R0` far from the reset while the live burn is below `R0` per hour,
continuous and never increasing as the reset nears, and 0 within 6 hours of it whatever the live
burn. The 10%, 48 h, 6 h and 1 h are named settings (`WeeklyAdmissionConfig`), replaceable. Why: the quota still unspent at the weekly reset is lost (`MAS-AREQ7`), and removing that loss is what this campaign is for, so the margin must not itself become a reason to leave quota unspent near the reset. Near the reset each session's counted horizon `min(d_i, T_r)` also shrinks by itself, so the burn the test adds up falls with it. What is not guaranteed: the taper removes the reserve as a reason for unspent quota; it cannot guarantee that the weekly limit is spent, which depends on demand and on the expected-burn test, and a session cut off by the weekly limit within the last 6 h loses at most those hours. The numbers 48 h and 6 h are proposals, replaceable, tuned by `X15` (`SEL-T-131`); the test is `SEL-T-134`, its falsifying mutation `MUT-114`.

<a id="mas-experiments"></a>

#### Experiments

Offline backtests and simulations on synthetic traces now, and on recorded metadata-only traces
later (the replay input of the [test strategy](Account-Selection-Test-Strategy.md#sel-replay)).
Each has a question, the alternatives, the metric, and a go/no-go rule; a result that misses its
rule keeps the fallback of the element and files an issue ([Recording failures](Account-Selection-Test-Strategy.md#sel-issues)).

| ID  | Question                                                         | Alternatives                                                                                                                               | Metric and go/no-go                                                                                                                                                                      |
| --- | ---------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| X1  | Is description text worth hashing for burn?                      | hashed BoW; per-project EWMA stratum; agent pool                                                                                           | Pinball loss of the 0.9 burn head after 100 sessions. Go for BoW only if it beats per-project EWMA by at least 10% on workloads with in-class variance; otherwise `features = "project"` |
| X2  | Which quantile estimator for the forecast?                       | seasonal lognormal; empirical block-resample                                                                                               | Coverage within 5 points of $q$ and lower pinball loss over the 8-week backtest on seasonal, bursty, step and intermittent traces                                                        |
| X3  | Pool floor, latest-reset first, or spread, or per-account floor? | three placements; derived $q^\*$ vs fixed 0.9                                                                                              | Expected cost $J$ and waste at equal reachability; choose the lowest waste whose reachability is at least $q - 0.02$                                                                     |
| X4  | Margin, burn quantile and fail-safe cap of the gate              | $\mu \in \{0.05, 0.10, 0.15, 0.25\}$; p80, p90, p95; sum of quantiles vs aggregate; fail-safe 4, 8, 25; observed-rate window 2, 10, 30 min | Smallest $\mu$ with breach at most $\beta$ at 1x and within ceilings at 3x, and throughput at least 0.9 of the clairvoyant gate                                                          |
| X5  | Hysteresis widths                                                | gate $h \in \{0, 0.03, 0.05, 0.10\}$; holder band 1.2, 1.5, 2.0                                                                            | Flips per hour at 10% noise at most 4 and idle capacity added at most 3%; the narrowest band that meets both                                                                             |
| X6  | Horizon default and the boost and pace weights                   | horizon 1 to 4 days; $W_{\text{over}}$ 0, 10, 20, 40; $W_{\text{pace}}$ 0, 1, 2, 4                                                         | Waste and time-to-deplete against the offline optimum with breach rate unchanged; fairness at least 0.98; the weights whose result is on the Pareto front                                |
| X7  | Queue bounds and backfill                                        | `queue-max-wait` 15, 30, 60 min; backfill limit 5, 10, 20                                                                                  | Starvation count zero, p95 wait within the bound at load 0.8, and total override share below 1% of scheduled launches                                                                    |
| X8  | Advisor thresholds and lever estimates                           | threshold grids; replay vs closed-form effect                                                                                              | Precision and recall at least 0.9 on labeled fleets; replay error at most 20%                                                                                                            |
| X9  | Cold start of the estimator                                      | ladder as specified; shorter or longer rung-1 threshold                                                                                    | Sessions until the 0.9-head coverage enters $[0.85, 0.95]$ at most 50 on stationary workloads, with breach rate during the warm-up no worse than the cap                                 |
| X10 | Mass resets                                                      | anchored vs unanchored deadline; announced-reset token rule                                                                                | Zero false overdue accounts and no wasted token over simulated mass-reset days                                                                                                           |

**Entitlement experiments** (`MAS-AREQ6`; same rules as above):

| ID  | Question                                                      | Alternatives                                                                                                                                              | Metric and go/no-go                                                                                                                           |
| --- | ------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| X11 | Freshness bounds and re-read cadence of the entitlement state | $A \in \{6, 24, 72\}$ h; $G \in \{24, 48, 96\}$ h; re-read $\in \{1, 6, 24\}$ h; plan-change process (one per account per 60 days) with each signal's lag | Wrong inclusions beyond $D$ must be zero; the widest bounds with unnecessary exclusions at most 1% (FM-16) and the fewest re-reads            |
| X12 | Does the catalog resolve the labels the fleet really has?     | embedded catalog alone; with overlay; labels replayed from recorded facts                                                                                 | Share of observed `(provider, label)` pairs resolved at least 0.95, else that provider stays in `advise` and the unlisted labels are reported |

**Banked reset experiment** (decided 2026-11-14, OD-28 to OD-35; the experiment itself is proposed): `X13` is defined with its records in [Banked reset credits](#mas-reset-credits).

**Research effect on the experiments (2026-10-25, [findings](#mas-research)).** `X11` is reshaped: it
runs per source, its id-token lag levels reach the access-token lifetime (unknown, probe P1), and which
source is primary is settled by evidence (C1), not by the experiment. `X12` is partly settled for the
ChatGPT labels (the vocabulary is enumerated in the findings) and still needed for the labels the fleet
really shows and for Claude and Gemini. `X10` stays: off-schedule resets are real but announced after
the fact. `X1` to `X9` are unchanged; no experiment became unnecessary.

**Calibrating defaults.** The defaults in this section (the quantile, the margin, the horizon, the
hysteresis widths and the weights) stand until an experiment's go/no-go result changes them. On
synthetic traces the result fixes the shipped default; when recorded traces exist the same
experiment is rerun on them, a default moves only if the recorded result is better by more than the
experiment's noise (the 95% interval over seeds), and the decision, the numbers and the trace
identifier are recorded in the spec.

<a id="mas-verification"></a>

#### Verification strategy

The verification strategy is the separate document
[Account-Selection-Test-Strategy.md](Account-Selection-Test-Strategy.md) (🚧 proposed, test-first;
its tests are planned in [Model-Access-And-Reserve-Planning](../milestones/2026-11-15-Model-Access-And-Reserve-Planning.milestones.org)). It derives its safety and liveness properties from `MAS-AREQ1`..`MAS-AREQ5`
and, in its [entitlement section](Account-Selection-Test-Strategy.md#sel-entitlement), from `MAS-AREQ6`, and in its [expiry-ordering section](Account-Selection-Test-Strategy.md#sel-expiry) from `MAS-AREQ7`,
specifies the deterministic simulator, the oracle fixtures, the scenario catalog and the mutation
gate, and maps every requirement, invariant and design element to the tests that prove it
(`SEL-T-*`). The earlier names of this section (`test_mas_sim_*`, `test_mas_forecast_*`,
`test_mas_reserve_*`, `test_mas_access_*`, `test_mas_select_*`, `test_mas_parity_proxy_local`,
`test_mas_concurrent_overshoot_bounded`) are the Rust names of the tests whose ids the mapping
table gives.

<a id="data-contract-questions-for-account-limits"></a>

#### Data contract questions for account-limits

Open, to be answered by the account-limits campaign; this design assumes no answer.

_Research pass, 2026-10-25._ Each question below carries a **Research** paragraph: ANSWERED (with the
source and a confidence), PARTLY (what is known and what remains) or STILL OPEN (why research cannot
settle it and who can). Sources are evidence ids of the [evidence register](#mas-evidence); the
design changes that follow are in the [research findings](#mas-research). Totals: 10 answered, 33
partly, 4 open. The numbering is unchanged, and the design still assumes no answer: an answer changes
the design only where the findings say so.

1. Per-model window granularity: which providers expose a per-model window (as `scope`) in
   `account_limit_windows`, and which put every model in the account-wide window? For the second
   kind, can the store record which models share the window?

   **Research 2026-10-25: PARTLY, high for the code, medium for the providers.** Per-model windows
   reach the store for three providers. Claude: `seven_day_opus`, `seven_day_sonnet`, other
   `seven_day_<x>` members and `limits[]` entries of kind `weekly_scoped`, stored as `weekly` with
   `scope` the normalized model display name. Codex: every `additional_rate_limits[]` entry is its
   own limit id and becomes the `scope`. Gemini: one `<modelId>/<tokenType>` bucket per model. Every
   other window is account-wide (`scope = ''`): the Claude five-hour and weekly windows are shared
   by all models (official), Codex's top-level windows are the account-wide ones with additional
   limits on top (code), and the Code Assist documents describe one daily count across models
   although its quota API lists per-model buckets (which one binds is unverified). The store cannot
   say which models share the account-wide window, and it keeps no mapping from `scope` to a
   canonical `model_id`: the alias table of this design must supply both. _(EV1, EV2, EV3, EV22,
   EV32)_

2. Do AL8 usage bodies carry a per-model breakdown (`model_breakdown`, `limits[].scope.model`, a
   Gemini `buckets[]` `modelId`), and is it stored or dropped today?

   **Research 2026-10-25: ANSWERED, high.** Yes, and they are stored (`account_limit_windows` and
   `account_limit_observations`, `source = proxy_body` or `provider_api`): Claude per-model weekly
   windows, Codex additional limits, Gemini buckets. Dropped today: the Codex `normal_model_slug`
   (the model an additional limit belongs to, which Codex's own client reads), the
   `x-codex-active-limit` header (the limit a request counted against) and
   `rate_limit_reset_credits`. The legacy `UsageRecord.model_breakdown` is not fed by AL8. Whether
   the Max-only Fable weekly window appears in the Claude body is unverified (probe P3). _(EV1, EV2,
   EV17, EV24)_

3. Is the unit of each window (requests, messages, tokens, credits) always known, and where a
   window reports only `used_percent`, can the store keep the paired served units so that capacity
   in units can be calibrated?

   **Research 2026-10-25: ANSWERED, high.** No, and the paired units are not stored. Claude and
   Codex subscription windows carry `used_percent` only (`unit`, `used` and `limit_value` are NULL).
   Units appear for credit balances, Gemini buckets (`unit` is the `tokenType`; `used` and
   `limit_value` are derived from `remainingAmount` and `remainingFraction`) and API-key counters.
   No served-units series exists per account: per-request token usage exists only as `LlmRequest`
   events when capture-all is on. For subscriptions, calibrating $\hat C_5$ is therefore required
   for every plan, not a fallback, and the weights differ by model and speed mode (Codex documents
   multiples for its fast modes). _(EV2, EV3, EV8, EV29)_

4. Where does the plan/model entitlement come from for each provider: the usage body, a
   plan-catalog lookup, or the first denial? Which `plan_tier` values are stable enough to key a
   catalog on?

   **Research 2026-10-25: PARTLY, high for ChatGPT, medium for Claude and Gemini.** ChatGPT has
   three sources of different freshness: the id-token claim (frozen at issue), `plan_type` of
   `wham/usage` (a required field, polled by AL12b) and `GET wham/accounts/check` (a per-account
   `plan_type` that Codex's client documents as independent of token claims), plus the
   `usage_not_included` denial. Claude has the stored `subscriptionType` (with `rateLimitTier`) and
   `GET /api/oauth/profile` (observed in Claude Code traffic, needs `user:profile`, response schema
   not recorded); the usage body names no plan. Gemini has the `loadCodeAssist` tier. For xAI none
   was found. Stable labels: ChatGPT has a closed, enumerated vocabulary with aliases (table in the
   findings); Claude shows `pro`, `max`, `team`, `enterprise` in specs (`free` unverified); Gemini
   tier ids are an open set. Key the catalog on `(provider, kind, label)` for ChatGPT, on
   `(label, rateLimitTier)` for Claude and on the id for Gemini, with the documented daily cap as an
   attribute. _(EV4, EV12, EV14, EV17, EV19)_

5. How is a model-not-available response distinguished from a rate limit in the proxy's
   recording, and can it be recorded as an observation?

   **Research 2026-10-25: PARTLY, medium.** The wire shapes are known for some providers. ChatGPT or
   Codex: a plan that lacks Codex is a 429 with `error.type = usage_not_included`; a spent window is
   a 429 `usage_limit_reached` (with `plan_type`, `resets_at`, `limit_window_minutes`,
   `x-codex-active-limit`); other quota codes (`insufficient_quota`, `credit_balance_exhausted`,
   spend-limit codes) are a third class; an unsupported model is a 400 `invalid_request` whose
   message names a model that is not supported with a ChatGPT account (a Codex test fixture,
   medium). Claude Code prints plan or organization messages for a model ("not available with the
   Pro plan", "restricted by your organization's settings"); their HTTP status was not found. Claude
   API: 403 `permission_error`, 404 `not_found_error`, 429 `rate_limit_error`, 400 for a spend limit
   the user set. Gemini: 404 model not found, 429 `QUOTA_EXHAUSTED` versus `RATE_LIMIT_EXCEEDED`,
   and a message with `limit: 0`. Agent Harbor records none of this: the recorder reads limit
   headers and usage bodies only, and the fault classifier has no entitlement class (a
   `usage_not_included` 429 matches no usage-limit marker, so it is read as a bare limit; defect D1
   of the findings). _(EV1, EV6, EV16, EV20, EV23, EV27)_

6. Does session history attribute model per request (and per mid-session switch), with token and
   request counts, or only a session-level model?

   **Research 2026-10-25: ANSWERED, high, with the condition that capture-all is on.** Yes, per
   request: an `LlmRequest` event carries `model`, the full `TokenUsage` (input, output, cache read
   and creation with the 5-minute and 1-hour split), `serving_credential_account` (per request,
   because the proxy can switch mid-session) and `is_session_tied`; `cache_gap_samples` keeps
   (session, request time, surface, model, gap, hit) for session-tied requests. The session row has
   no model and no counts; a mid-session switch shows as a lineage entry and the first request on
   the new account. A session-level model is not enough in any case: sub-agents can run on another
   model than the main session. Counts per model are derivable from the events; they are not stored
   as a demand series. _(EV7, EV8, EV22)_

7. Retention: AL18 keeps 48 hours / 30 days / 180 days of observations. Are 90 days of hourly
   per-model demand buckets acceptable as a separate table, and who owns pruning?

   **Research 2026-10-25: PARTLY, high.** AL18 covers window history only (48 hours full, hourly for
   30 days, daily for 180 days) and is not built. A 90-day hourly per-model demand table is a new
   table with no owner, and its source events (`LlmRequest`) exist only with capture-all on, which
   is off by default. The size is small (models times 24 times 90 rows per organization). Needs an
   operator decision on the owner of pruning and on whether per-request model and usage capture is
   on by default for planner inputs. _(EV8, EV11)_

8. Does an observation for a window reset carry a reliable `reset_at_ms` for every provider that
   scarce models come from, including windows that roll rather than reset at a fixed instant?

   **Research 2026-10-25: PARTLY, medium.** Absolute resets: Claude headers (Unix seconds) and body
   (`resets_at`), Codex headers and body (`reset_at`; a relative `reset_after_seconds` is converted
   with the observing clock and marked `reset_basis = relative`), Gemini `resetTime`. No fixed
   instant: API-key counters (the `-reset` header is the time the bucket is fully replenished) and
   per-minute windows. A window may legitimately report no reset (Codex's own rule: a 0% window with
   no length and no reset carries no data). Whether every Claude per-model weekly entry carries
   `resets_at` is unverified (probe P3). _(EV1, EV2, EV27)_

9. Can multi-device sync (AL17) carry derived rows (access map, `reserve_plan`) with the same
   `org_id` scoping and skew handling as observations?

   **Research 2026-10-25: PARTLY, medium.** Not today: synchronization (AL15 to AL17) moves
   observations and credential-facts rows, AL17 is not built, and no derived table (access map,
   `reserve_plan`) exists or is carried. Recommendation, not a finding: do not sync derived rows.
   They are pure functions of synced observations and are recomputed by the planner owner (E16),
   which avoids skew handling for them; only `operator` and `observed_denial` access rows are inputs
   that need carrying. _(EV3, EV11)_

10. Can the collectors tell that a banked reset (`available_resets`) is triggerable headlessly (S6/D6),
    so that the planner may count it as an arrival?

    **Research 2026-10-25: ANSWERED, medium-high.** Claude: no. A Claude limit reset is redeemed in
    Settings > Usage on the web or Desktop; the help page says the button is not available in Claude
    Code and mentions no API. One offer restores either the five-hour or the weekly limit and
    expires at a stated time, so the planner counts 0. Codex: the client has list and consume calls
    (`wham/rate-limit-reset-credits`; the answer code is `reset`, `nothing_to_reset`, `no_credit` or
    `already_redeemed`, with `windows_reset`), so a headless trigger exists in principle; Agent
    Harbor calling it is unverified and the effect is irreversible. AL8 does not read
    `rate_limit_reset_credits.available_count` from the usage body today. _(EV2, EV17, EV24)_

11. Model identity: what model string does each provider report in limit scopes, usage bodies and
    error bodies (`weekly/opus`, a Gemini `modelId`, a Codex limit name), and can the store keep
    the provider's raw string next to a canonical id so that the alias table can be audited?

    **Research 2026-10-25: PARTLY, medium.** Raw strings: Claude body key names (`seven_day_opus`)
    and `scope.model.display_name`; Codex `metered_feature` (limit id), `limit_name` and
    `normal_model_slug`; Gemini `modelId`. The store keeps a normalized `scope` and, in `label`, the
    provider's own window name (key, limit name or `modelId`), so most raw strings survive; the
    Claude display name is normalized and lost, the Codex slug is dropped, and request or error
    bodies carry the model in a field the recorder does not read. A canonical-id column next to the
    raw string is a new field. _(EV2)_

12. Can the store tell usage that did not pass through Agent Harbor (movement of `used_percent`
    with no served request) from usage that did, per account, so that the background drain can be
    estimated apart from the demand being forecast?

    **Research 2026-10-25: STILL OPEN, n/a.** Not settled by research. The store holds
    `used_percent` movement and no served-units ledger to compare it with. Provider facts make
    background drain certain but not measurable: Claude and ChatGPT share one allowance across web,
    desktop, IDE and CLI, and Claude Code's `/usage` excludes other devices. Who can settle it:
    account-limits (a served-units series per account from `LlmRequest` events or proxy counters)
    plus one live comparison (probe P10). _(EV8, EV22)_
    Approved 2026-11-05 (operator): the served series is the per-request usage record of
    [LLM-Request-Capture.md LRC-AREQ1](LLM-Request-Capture.md#lrc-areq1), and the dollar calibration
    of [Plan cost](#mas-plan-cost) uses it; probe P10 is that calibration's first live check.

13. Does any provider report a window that rolls continuously (no reset instant), and how does the
    store record its length and its refill, given that `reset_at_ms` is then absent or moving?

    **Research 2026-10-25: PARTLY, high for API keys, low for the subscription windows.** Yes for
    API-key accounts: the Claude API uses a token bucket "continuously replenished", so a `-reset`
    header names the time of full replenishment, not a window end; per-minute windows roll the same
    way. Claude subscription windows are called rolling for Team seats but the headers still give an
    absolute reset. In the store such a window is `per_minute` with a moving `reset_at_ms` and no
    `window_seconds`; nothing else marks it as continuously refilling. A third party calls the Codex
    five-hour window sliding (low). _(EV1, EV22, EV27)_

14. Is the capture-session opening request of the remote proxy allowed to carry a `model` hint
    (G1 protocol addition), and does every launcher know the model at that point?

    **Research 2026-10-25: PARTLY, high.** Not allowed today: the capture-session request is closed
    (`deny_unknown_fields`) and has no `model`, so a host that does not know the field answers an
    invalid request and a device must not send it without an advertisement (question 27). A launcher
    knows the requested model at opening for a fresh launch (`--model`, repository or agent
    default); a Claude Code session can later change model or run sub-agents on others, so the hint
    is only the opening model. _(EV9)_

15. Does the session history keep, per session, the served units in 5-minute buckets (or at least
    the mean rate, the peak rate and the active span) and the input and output token and request
    counts, so that a session's burn rate and its upper tail can be labeled (extends questions 3
    and 6)?

    **Research 2026-10-25: PARTLY, high.** Per-request counts and token usage exist (`LlmRequest`,
    with capture-all on), so 5-minute buckets, mean and peak rates, active span, request counts and
    input and output tokens are derivable. They are not stored as a series and are in tokens, not
    plan units. Session start and end times are on the row. _(EV7, EV8)_

16. Can the launcher or the scheduler supply, per session, the task or campaign description, a
    campaign id and an opaque project-class id, and may the hashed word counts (never the words) be
    stored with the label for 90 days?

    **Research 2026-10-25: PARTLY, high.** The session row carries `project_id`, `task_id`, `role`
    and parent ids, which can serve as an opaque project-class id. No campaign id or description is
    stored in the planned form and no hashed word counts exist. Whether hashed counts may be kept
    for 90 days remains an operator decision. _(EV7)_

17. How is the end of a session recorded (finished, killed, crashed, switched on a limit, moved to
    another device), so that a total cut short is a lower bound and not a label?

    **Research 2026-10-25: PARTLY, medium.** Re-bindings carry a reason (`initial`,
    `fork_inherited`, `rate_limit`, `auth_failure`, `resume_account_unavailable`,
    `executor_migration`) and a durable `SessionAccountSwitched` event. End states are `completed`,
    `failed`, `cancelled`, `stopped`, `finished`, `reclaimed`; whether a crash or a kill maps to
    `failed` or `reclaimed` was not verified. Design addition needed: a lineage reason for an
    entitlement-driven re-bind (`entitlement_lost`). _(EV7)_

18. Can the daemon see the units served in the last 30 minutes by each live session of a local
    launch that does not pass through the proxy, so that live burn is measured and not only
    predicted?

    **Research 2026-10-25: PARTLY, medium.** Only for sessions whose traffic passes the capture
    proxy with capture-all on: each request's usage then arrives as an `LlmRequest` event with its
    account, so a 30-minute served-units sum per live session is computable. A local launch outside
    the proxy (ambient credentials) has no such signal. _(EV8)_

19. Does a provider's 5-hour window open on the first request and report a reset instant from
    then on, and how does an observation say that no window is open?

    **Research 2026-10-25: PARTLY, low-medium.** The start rule is not documented. Claude pages say
    the session limit "resets every five hours" without saying when the first window opens
    (third-party guides say the first message). Codex documents that the weekly period starts with
    the first request after a reset, and not the five-hour rule. "No window open" is representable:
    Anthropic body members may be `null` (the recognizer accepts it) and Codex reports a 0% window
    with no length and no reset as no data. Probes P3 and P4 settle both. _(EV2, EV24, EV30)_

20. Which store holds the planned work (scheduled tasks and campaigns) with the model it requires
    and its expected size, and can it expose `{ model, from, to, units_p50, units_sigma, kind }`
    (the planned-work calendar that feeds the mandatory forecast)?

    **Research 2026-10-25: STILL OPEN, n/a.** No store holds planned work with a required model and
    an expected size: no table or type with `units_p50`, a calendar or a campaign size exists in the
    code, only this proposal. Who can settle it: the scheduler and campaign owners; account-limits
    cannot. _(code search)_

21. Do the scheduler and fleet specs expose the task backlog (queued launches with the reason each
    waits: resources, schedule, dependency) and host CPU and RAM use, as the `FleetLoadSnapshot`
    that the capacity-balance advisor needs?

    **Research 2026-10-25: STILL OPEN, n/a.** `FleetLoadSnapshot` exists only in this spec and the
    test strategy; no code produces a backlog with waiting reasons or host CPU and RAM use for the
    advisor. Who can settle it: the scheduler and executor specs. _(code search)_

22. Does the proxy or the launcher record denied attempts while a model is cut off (a count per
    model and interval), so that demand during a cut-off is not censored?

    **Research 2026-10-25: ANSWERED, high.** No. The proxy recorder reads limit headers and usage
    bodies only, and a 401 or 403 is not recorded; a refused request (a 429 `usage_not_included`, a
    404 or 400 for an unavailable model) leaves no row, counter or event in the limits store. Demand
    during a cut-off is censored today. _(EV1, EV6)_

23. Do providers announce a provider-wide reset in advance, and is an off-schedule reset observable
    (a fresh window while the old `reset_at_ms` is more than two hours away)?

    **Research 2026-10-25: PARTLY, low-medium.** No provider documents scheduled provider-wide
    resets. Off-schedule resets do occur and are announced after the fact: a third-party report has
    OpenAI resetting Codex limits twice on one day in July 2026 and removing then restoring the
    five-hour window; both Anthropic and OpenAI hand out per-user resets with an expiry shown in the
    account UI. "Announced in advance" therefore has no real source today, and the off-schedule
    detector (a fresh window while the old reset is more than 2 hours away) is the working signal.
    _(EV24, EV30)_

24. Does cashing a banked usage-reset token restart the account's window clock, or only restore
    the quota within the old window, and does any provider lower the used share inside a window
    without changing its reset instant (a credit, a correction)?

    **Research 2026-10-25: PARTLY, high for Claude, medium-low for Codex.** Claude: a reset
    restores the five-hour or the weekly limit and "does not change your schedule"; weekly limits
    keep their usual day and time. The used share falls inside a window with the same reset instant,
    which is exactly the credit case of the reading-hygiene rule (official, dated 2026-09-22).
    Codex: one consume call reports how many windows were reset; the help-center text quoted by a
    search result says a reset restores both windows and the next weekly period starts with the
    first request after it (the reset instant moves), but the page itself could not be fetched. A
    correction that lowers the share without a reset: not documented. _(EV17, EV24, EV30)_

25. May the proxy answer a capture-session opening with `409 remote_proxy_admission_deferred`, and may the
    opening carry `launch_class`, `deferral_age_ms` and `burn_hint`; does the device scheduler have a
    retry path for that answer?

    **Research 2026-10-25: PARTLY, high.** Not today. The request has no `launch_class`,
    `deferral_age_ms` or `burn_hint`, and `409 remote_proxy_admission_deferred` does not exist; the
    only no-account answer is `502 remote_proxy_no_account`. All of it is additive protocol work,
    gated by the capability advertisement of question 27. A device-side retry path for a deferred
    opening was not found. _(EV9)_

26. Which models draw on the 5-hour window of an account and with what weights, so that one
    conversion $\hat C_5$ serves every model of the account?

    **Research 2026-10-25: PARTLY, medium.** One conversion per account is not enough. Claude: the
    session and weekly windows are shared by all models, "the model you choose affects how quickly
    you use your allowance", and Opus or Sonnet family limits sit on top; the weights are not
    published. Codex: models have different credit rates and speed modes consume limits at multiples
    (documented, for example 8x for the fastest mode of one model). Gemini counts requests, not
    tokens, as one daily count (Code Assist docs) or per-model buckets (quota API). Treat $\hat C_5$
    as per `(account, model class, mode)` with weights learned from served units against the
    movement of the percentage; a design change to the capacity-units step (C4). _(EV21, EV22,
    EV29)_

27. Does the proxy host advertise, before a device opens a capture session, which optional request
    fields it accepts (`model`, `launch_class`, `deferral_age_ms`, `burn_hint`), given that the
    request type rejects unknown fields today? Where does a device read it?

    **Research 2026-10-25: ANSWERED, high.** No advertisement exists and the request is closed, so
    an older host rejects an added field and a device has nowhere to read capabilities today. The
    design must add one (a capability list on an existing answer or a small read endpoint) before
    any hint is sent. _(EV9)_

28. Can the session registry attribute the traffic of sub-agents and parallel tool calls to the
    session that started them, so that a fan-out from one session to many is one session's burn
    and is seen within the observed-rate window?

    **Research 2026-10-25: PARTLY, medium.** Attribution is by the session's proxy credential
    (remote: the capture-session id as the Basic user name; local: the MITM instance's session
    binding), not by a per-request session header, so sub-agents and parallel tool calls of an agent
    process tree are the session's traffic as long as they inherit the proxy settings;
    `is_session_tied` separates conversation traffic from auxiliary calls. Claude agent teams run
    separate instances with their own contexts, and whether they inherit the proxy is unverified.
    One session can thus be many parallel streams, which is why the gate measures the observed rate.
    Sub-agent requests also use a shorter cache lifetime (5 minutes) and may use another model.
    _(EV8, EV9, EV10, EV22)_

29. What does a session re-bound to another account cost in units on its first requests (the
    context re-read into a cold cache), and can it be read from the first requests of re-bound
    sessions in the history?

    **Research 2026-10-25: PARTLY, medium.** Readable: after a switch, the first request's cache
    creation tokens (`cache_creation_input_tokens`, or `cache_write_tokens` in the OpenAI shape)
    with the account in `serving_credential_account` give the re-read size per re-bound session.
    Expected size: the whole context (the measured Claude Code prefix is 28,168 tokens for the
    stable part and about 38,900 at the first prompt; real contexts are larger). Cold behavior
    across accounts is documented only as isolation per organization or workspace (Anthropic,
    OpenAI); for the ChatGPT plan, Gemini and xAI it is undocumented, and no real two-account
    measurement exists (one account per provider on the test host). The cost in plan units is
    unknown (the API write price is 1.25x or 2x input; subscription accounting is not published).
    Probe P8. _(EV8, EV10)_

30. When one provider account is registered in more than one organization, does each organization
    see the other's usage only as a movement of `used_percent` (background drain), and may the
    two organizations plan independently on that basis?

    **Research 2026-10-25: PARTLY, medium.** Usage is a property of the provider account, so a
    second organization holding the same login would see the other's use only as a movement of the
    used share. Storage is keyed by `org_id`, so each organization keeps its own copies and cannot
    read the other's. One more fact: a ChatGPT login can hold several accounts (personal and
    workspaces) with different plans (`accounts/check`) and the token binds one, so two
    organizations on one login but different workspaces would be independent providers. Whether
    independent planning is acceptable is a policy call. _(EV3, EV17)_

31. Are the reset instants of the daily and weekly windows fixed in UTC, or tied to a calendar
    and time zone of the account or provider (so that a reset moves by an hour across a daylight
    saving change), and how does an observation say so?

    **Research 2026-10-25: PARTLY, documented for Claude, Gemini API keys and Anthropic API keys; unstated for Code Assist; medium-low for Codex.** Claude weekly: a fixed time assigned to
    the account, not tied to first use (official; the time zone of the instant is not stated). Codex
    weekly: seven days after the first request that follows a reset, so elapsed time with no
    calendar (medium-low); its five-hour window slides. Gemini API-key daily quota: midnight Pacific
    time (official), so it moves by one hour against UTC across daylight-saving changes and the day
    is 23 or 25 hours long. Code Assist daily quota: reset time not stated. Anthropic API monthly
    spend cap: 00:00 UTC on the 1st (official). GitHub Copilot monthly and OpenRouter day, week
    (Monday) and month: UTC (documented in code comments). An observation states only an absolute
    `reset_at_ms`; nothing says calendar versus elapsed. A per-`(provider, window)` reset rule
    (`utc_calendar`, `pacific_calendar`, `account_fixed_weekly`, `elapsed_from_first_request`)
    belongs in the catalog, not in each observation. The 2-hour off-schedule threshold already
    covers the one-hour daylight-saving shift. _(EV2, EV24, EV27, EV30, EV31, EV32)_

32. Which accounts have a `daily` or `per_minute` window that binds below the 5-hour window (so
    that the 5-hour admission alone would let a launch exhaust it), and do those bind per model?

    **Research 2026-10-25: PARTLY, medium-high.** Yes, several. Gemini Code Assist and CLI accounts
    are bound by a daily request count (1,000 to 2,000 per user by tier) and per-minute limits and
    have no five-hour window. Gemini API keys are bound by per-project per-model RPM, TPM and RPD;
    xAI API keys by per-team per-model RPS and TPM; Anthropic API keys by per-model-class RPM, ITPM
    and OTPM. Codex Pro currently has no five-hour limit (official pricing page); Plus and Business
    do. Per model: xAI, Gemini API keys and Anthropic API keys yes; Code Assist documents one
    aggregate count. Five-hour admission alone leaves these accounts unprotected, which supports
    generalizing the gate to the binding window of 24 hours or less (the open design choice on admission windows). _(EV21,
    EV27, EV29, EV31, EV32, EV33)_

33. ChatGPT entitlement capture: through which path does the daemon see the new id token of every
    refresh (the AH-managed home refresh, Codex's own refresh, the proxy host's custody refresh),
    does `chatgpt_plan_type` appear in every refresh answer, is the label updated in a token issued
    after a real plan change (and how soon), and is the id token's `iat` kept so that `as_of_ms` is
    the signal's time and not the read time?

    **Research 2026-10-25: PARTLY, high for the code, medium for the cadence.** Agent Harbor reads
    the id token from the stored login or the custody copy (`tokens.id_token`, decoded without
    verification) and keeps neither `iat` nor the file's `last_refresh`. In Codex's own refresh the
    answer's `id_token` is optional and replaces the stored one only when present, so a plan claim
    is not guaranteed in every refresh. Codex refreshes when the access token is within 5 minutes of
    its expiry (after 8 days only if the expiry cannot be read), so the claim is as old as the
    access-token lifetime allows; that lifetime was not found (read `iat` and `exp` in probe P1).
    The Agent Harbor home and custody refresh paths for Codex were not read in this pass. Whether
    and how soon a real plan change reaches a new token is unknown (probe P1). _(EV4, EV15)_

34. Claude entitlement: is `subscriptionType` rewritten when Claude Code refreshes the OAuth
    credential or only at login; what values exist (`free`, `pro`, `max`, `team`, `enterprise`);
    is there a quota-free source of the current plan (a profile or account endpoint) for an
    account whose stored credential predates a change; and does any setup token expose a plan?

    **Research 2026-10-25: PARTLY, medium for the code, low-medium for the reports.** Agent Harbor's
    own Claude refresh keeps the stored `subscriptionType` unchanged, so a stored label changes at a
    login (or if Claude Code rewrites it, unverified). Values seen in Agent Harbor specs: `pro`,
    `max`, `team`, `enterprise`, with `rateLimitTier` (for example a Max 20x tier). Reliability:
    third-party mirrors of Claude Code issues report `claude auth status` showing `pro` for a Max
    account (v2.1.104, April 2026) and the SDK's `accountInfo()` giving a misleading value to
    subscription users (January 2026), both closed. Quota-free current-plan source:
    `GET /api/oauth/profile` (observed, needs `user:profile`, rejects a setup token). A setup token
    carries no plan; it requires a paid plan and makes model requests only (official). The stored
    label is a hint and the profile call is the better source. _(EV5, EV12, EV26, EV28)_

35. xAI signal: does the Grok login file or an xAI account endpoint name a subscription tier, and
    does the model listing of an API key return only the models that key can use, without
    spending quota? What are its labels, and how does a team or key restriction appear?

    **Research 2026-10-25: PARTLY, medium.** The Grok `auth.json` (v0.2.73) holds token, expiry,
    user id, email, `principal_type`, `team_id` and OIDC metadata: no plan or tier. The xAI REST
    reference says `GET /v1/models` (and the language, image and video listings) return the models
    "available to the authenticating API key", which spends no quota; the Grok CLI itself calls
    `/v1/models` at startup with its OAuth bearer. Whether a subscription (OAuth) listing varies by
    plan, and how a team or key restriction appears, is not documented in what was read;
    subscription tiers are described only by third parties. xAI stays `not_gated` or `advise` as the
    design says (probe P6). _(EV13, EV33)_

36. Google signal: are `paidTier.id` and `currentTier.id` of `loadCodeAssist` stable labels that
    change on an upgrade or downgrade, is `paidTier` reliably present after an upgrade, how do
    Workspace and enterprise Code Assist tiers appear, and does the AI Studio model list reflect
    the key's access? Does an agy login expose any plan?

    **Research 2026-10-25: PARTLY, medium.** Gemini CLI takes `paidTier.id` before `currentTier.id`
    and falls back to the standard tier; ids are declared "a subset of all available tiers"
    (`free-tier`, `legacy-tier`, `standard-tier`), and the CLI recognises Ultra by the tier name
    containing "ultra", which suggests ids alone may not separate AI Pro from Ultra (unverified).
    `ineligibleTiers` carries reason codes (for example a Workspace user) and a 403
    `VALIDATION_REQUIRED` can interrupt. Whether `paidTier` reliably appears after an upgrade and
    how Workspace or enterprise tiers are named needs probe P5. An AI Studio key's model list was
    not checked. agy shows no plan. _(EV2, EV19, EV20)_

37. Storage: does the entitlement fact (`plan_label`, `source`, `as_of_ms`, `read_at_ms`,
    `previous_label`, `plan_changed_at_ms`) extend `account_credential_facts` or live in a sibling
    table; is it per device with a merge to the account (newest `as_of`, restrictive within 5
    minutes), and how does AL17 sync carry it under skew?

    **Research 2026-10-25: PARTLY, high.** Today `plan_tier` is one column of
    `account_credential_facts`, keyed (org, account, device), with `observed_at_ms` the read time
    and no `as_of`, `previous_label` or change time. Per-source rows are needed for questions 42 and
    45, so a sibling table keyed by (org, account, device, source) is the shape the evidence
    supports; the choice is account-limits'. Across devices the API takes the newest
    `observed_at_ms` among rows that state a plan (no restrictive tie rule); the schema keeps facts
    per device; AL17 sync is not built. _(EV3, EV11)_

38. Refresh and re-read: is the label re-read on every token refresh, on `ah credentials verify`
    and on `refresh-usage`, and by a scheduled re-read (default 6 hours) that also covers accounts
    that selection excludes or never uses? Can a selection read the stored credential locally
    (no network) when its label is older than `max-age`, and what does the re-read cost on a
    proxy host with a large custody store?

    **Research 2026-10-25: PARTLY, medium.** Existing triggers: the periodic recomputation of facts
    from local metadata, `ah credentials verify` and the legacy usage refresh (write
    `telemetry.plan_tier`), and the AL10 collectors (write the plan a usage answer names). No hook
    runs on an agent's own token refresh: the agent refreshes and Agent Harbor reads the file later.
    A local credential read needs no network, but a sealed credential cannot be read without a
    passphrase (`Sealed` metadata state) and yields no label. The cost on a proxy host with a large
    custody store was not measured. Network re-reads (`wham/usage`, `wham/accounts/check`, the
    Claude profile) are quota-free collectors of the class AL12 already runs, paced by the AL10
    scheduler. _(EV4, EV11)_

39. Detection latency: for each provider and signal, how long after a real plan change does the
    signal reflect it (until the next token refresh for an id token; at the next poll for a usage
    body), and how can the store measure it, so that `max-age`, `grace` and the re-read interval
    (experiment X11) rest on data?

    **Research 2026-10-25: STILL OPEN, n/a.** Latency can only be measured against a real plan
    change on a provider account. Research gives bounds, not measurements: the Codex id-token claim,
    until the next refresh (as long as the access-token lifetime, unknown); `wham/usage` and
    `accounts/check`, the next poll; the Claude stored label, until a login (Agent Harbor's refresh
    never rewrites it); the Claude profile, the next poll; the Gemini tier, the next
    `loadCodeAssist`. Who can settle it: the operator with one planned plan change, or probes P1 and
    P2 read at several moments (any disagreement between sources is a lower bound on lag). _(EV15,
    EV17)_

40. Exposure: do `GET /account-limits`, its WebSocket events and `ah credentials status --json`
    carry, per account and per need, `{state, plan_label, reason, as_of_ms, source, previous_label}`
    and the number of running sessions on an account that has lost a need, as
    additive fields, so that the exclusion reason is shown in the CLI and the WebUI?

    **Research 2026-10-25: ANSWERED, high.** Not today: `GET /account-limits` carries `plan_tier`,
    `plan_tier_source` and per-device facts with `observed_at_ms` and `source`, and no state,
    reason, previous label or running-session count. The contract already grows by additive optional
    fields (`refused_requests` and `last_variant` use serde defaults and `skip_serializing_if`), so
    the fields asked for can be added without breaking old clients; the running-session count joins
    `sessions.associated_account`, which is indexed. _(EV3, EV7)_

41. Entitlement-class denials: how does each provider's error body distinguish "the plan does not
    include this agent or model" from "model not available" (question 5) and from a rate limit,
    can it be recorded as an observation with the plan label at that time, and is it free of
    content?

    **Research 2026-10-25: PARTLY, medium.** Distinguishing shapes (question 5): ChatGPT
    `usage_not_included` is a typed short code and `usage_limit_reached` carries `plan_type`; Gemini
    separates `limit: 0` and `QUOTA_EXHAUSTED` from `RATE_LIMIT_EXCEEDED`; Claude Code's plan
    messages have no HTTP status on record. The `type` and `code` strings are enum-like and
    content-free; message text can name models and must not be stored. Recording with the plan label
    at that time is possible because facts hold the label. Not implemented: no recorder and no fault
    class (defect D1). _(EV6, EV16, EV20, EV23)_

42. Staleness timestamps: does the store keep `as_of_ms` and `read_at_ms` separately, and `iat` or
    a credential write time when no `iat` exists, with future-dated values clamped as other
    readings are, so that freshness is computed from the signal's time?

    **Research 2026-10-25: ANSWERED, high.** No. `observed_at_ms` of a facts row is the read time,
    the id token's `iat` is not kept, and no `read_at_ms` exists. The window path clamps
    future-dated observations (`future_skew`, 60 s); facts rows are not clamped. Both fields and the
    clamp are additions. _(EV3, EV4)_

43. Organization and team variants: do team, business, enterprise and education plans (ChatGPT
    `team`, Claude Team and Enterprise, Code Assist enterprise) carry a seat or workspace role
    that an administrator can change to disable an agent for a seat, does the signal expose it,
    and how should the catalog key a plan with variants?

    **Research 2026-10-25: PARTLY, medium.** Variants exist and some are admin-changeable. ChatGPT:
    team-like (`team`, `self_serve_business_*`), business-like (`business`, `ent26`,
    `enterprise_cbp_*`), education and science families; limits distinguish workspace owner from
    member; on Enterprise and Edu the newest model is off until an administrator enables it; one
    login can list several accounts. Claude: Team seat tiers Standard and Premium; Enterprise
    seat-based (limits) versus usage-based (API rates, no per-seat limits); Enterprise admins can
    disable individual models (not Haiku) and managed settings restrict `availableModels`. The
    signals expose the plan family (label, `rateLimitTier`) but not the seat tier or the admin's
    model switches, which show only as a denial or in a model listing. Catalog keying:
    `(provider, kind, label[, rate-limit tier])`, with the admin gate a model-level `unknown` until
    a listing or a denial says otherwise. _(EV14, EV16, EV22, EV25, EV29)_

44. Credentials with no plan by design: how does the store represent "no plan signal by design"
    (an API key, a setup token, an agy login, a browser session) apart from "signal missing", so
    that status shows `not_gated` for the first and `entitlement_unknown_no_signal` for the second?

    **Research 2026-10-25: ANSWERED, high, as a design inference from existing fields.** No new
    storage is needed. `credential_kind` (`static-key`, `long-lived-issued-token`, `rotating-token`,
    `browser-session`) and the limit provider already tell "no plan by design" (API key, setup
    token, agy, browser session) from "signal missing" (a kind and provider that the catalog says
    have a signal, with `plan_tier` NULL). `not_gated` is a catalog property of the
    `(provider, kind)` row and `entitlement_unknown_no_signal` is the absence of a fact where the
    row expects one. _(EV3, EV4)_

45. Several sources for one label: when the id-token claim and the usage-body `plan_type` (or the
    `x-codex-*` window set) disagree, is each source stored with its own `as_of_ms`, so that the
    contradiction rule can be applied and shown?

    **Research 2026-10-25: ANSWERED, high.** No. One `plan_tier` per device row: when a collector
    reports a different plan the merge replaces the label and its source, and the next recomputation
    from the credential puts the credential's label back, so the id-token label and the usage-body
    label are never held together and a contradiction cannot be detected (it would flip-flop). The
    sources do differ in practice (Codex documents its accounts endpoint as independent of token
    claims). Per-source storage with its own `as_of` is required (question 37). _(EV3, EV17)_

46. Privacy audit: does every collector keep only a label that passes the label check, and drop
    the rest of the claim object (which carries account and organization identifiers) before
    storage, logging and sync, and is there a canary test for it in the collectors' suites?

    **Research 2026-10-25: PARTLY, high for the code.** Two label checks exist
    (`plausible_plan_name` for credentials, `plan_tier_name` for collectors). Both accept only a
    short `a-z0-9_-` string, read the claim in memory and return just the string, and a unit test
    feeds token-shaped strings. No canary test through logs, rows and sync was found. Mismatches
    with the design: no leading-letter rule; uppercase is rejected, but Codex lowercases raw values,
    so a mixed-case claim would be dropped silently (normalize before the check); the longest
    ChatGPT label is 31 characters, so the 32-character cap has one character of slack. _(EV4,
    EV14)_

47. Account on several devices or in several organizations: the plan is a property of the account
    while expiries are per device; is one merged value acceptable for selection at the proxy host,
    and does each organization read the label from its own copy of the credential only?

    **Research 2026-10-25: PARTLY, medium.** Merging across devices today is "the newest row that
    states a plan"; the restrictive-within-5-minutes rule is not implemented. Each organization
    reads facts of its own `org_id`, so independent copies are the norm. The plan is a property of
    the account in use, not of the login: a ChatGPT login can hold a personal account and workspaces
    with different plans, and the token's account id selects one, so the merge key must include that
    account, and a merged value is acceptable only for tokens bound to the same ChatGPT account.
    _(EV3, EV17)_

_Added 2026-10-25 for banked reset credits (decided by the operator 2026-11-14 as OD-28 to OD-35); these are not counted in the totals above and have no research pass. Where the Codex source (`EV34`) already answers part of one, it is said. They extend questions 10 and 24, whose text stands._

48. Capture of the banked-reset fact: may the store keep, per `(org_id, account_id, device_id)`, `available_count`, the list's per-credit `credit_ref` (a hash of the opaque id), `status`, `granted_at`, optional `expires_at`, the `source` and the `as_of_ms` (the response's own poll time), and drop titles and descriptions? Is it columns of `account_credential_facts` or a sibling table, and does the usage-poll parser read `rate_limit_reset_credits` (defect D2)? `EV34` gives the wire shape only.

49. Count semantics: does `available_count` exclude expired and `redeeming` credits, and what does the list report for them? Codex trusts the count and lists only `available` credits, soonest expiry first, at most `available_count` of them (`reset_credits.rs:17-45`); which wins when they disagree (this spec uses the minimum and reports `credit_count_mismatch`)?

50. Expiry: is `expires_at` always present for a granted credit, or can it be absent ("does not expire" in Codex)? The earlier design assumed 30 days from the grant (D6); does the source confirm it, and does the expiry stop a claim exactly at the instant?

51. The consume outcome: what does the store keep of `code` and `windows_reset`; does `nothing_to_reset` spend a credit; does `windows_reset` equal 2 when both windows are restored, and 1 when only one is eligible; is `no_credit` also returned for a specific `credit_id` that is gone?

52. Schedule effect: after a claim, what do the 5-hour and weekly `reset_at` values read, immediately and after the first request (the help-center text of question 24 says the next weekly period starts with the first request)? This cannot be probed (no probe consumes); it can only be learned passively from a claim the operator makes by hand, recorded with the readings before and after. Until then the simulator treats the shift as a parameter (`shift_later`, `shift_none`, `shift_earlier`).

53. Header handling: does the usage body differ with and without `x-openai-codex-luna-reserve`, what exactly does "record experiment exposure" change for an account, and does Agent Harbor ever count as a client that applies Luna Reserve? The recommended answer is no (OD-30). Codex's passive reader returns the credits without the header (`rate_limit_resets.rs:23-26`), which this spec relies on.

54. Idempotency of `redeem_request_id`: its scope (per account or per credit), how long the provider remembers it, and whether a retry after a lost response returns `already_redeemed` (as the Codex wrapper expects, `account.rs:430-432`) rather than spending a second credit. The retry rule of this spec depends on it.

55. Which base URL and path style do Agent Harbor's calls use (`/wham/...` on the ChatGPT backend, or `/api/codex/...`), what authentication do they need (a ChatGPT login only: `account_processor/rate_limit_resets.rs:108-112`), and does a FedRAMP account or an API-key Codex login simply have no credits? The capture proxy refuses these endpoints for sessions (`LLM-Request-Capture.md`), so the call must be the daemon's own.

56. Cost and supply growth: does a claim spend model quota or money, are credits granted on a schedule, a promotion or a referral (D6 says earned), and should the forecast model future grants? This spec counts only credits already held.

57. Other providers: is the Claude `/limit-reset` A/B command real, headless and readable (count, expiry), and does any Gemini, xAI or agy surface offer a reset? Today: Claude not confirmed (question 10), `third-party/gemini-cli` at `76e4d7c04` has no reset-credit code.

<a id="mas-challenges"></a>

#### Open design choices for review

- Placing the floor on the latest-reset account first (cost argument above) against spreading it.
- The lognormal quantile with backtested $\sigma$ against an empirical-quantile estimator.
- Pool-level floor with a per-account placement, against a per-account floor.
- Default `mode = "off"` rather than `advise`. _Decided 2026-11-14 (OD-16): enforce at once._
- The 5-hour limit as a hard filter with a reasoned fail-open (operator's direction), against a
  large score weight; and a fixed concurrency ceiling while the gate is available. _Decided 2026-11-14 (OD-10): no fixed ceiling; the configured cap is only a fail-safe._
- Summing the per-session 0.9 burn quantiles in the gate (a bound in neither direction,
  [§ Five-hour admission](#mas-admission)) against an aggregate quantile of the live set.
- Hashed description words as estimator features, which widen "metadata only" to hashed counts
  of operator-typed text, against project-level features only. _Decided 2026-11-14 (OD-6): allowed, as configured._
- Anchoring the depletion deadline to the latest reset event, and relaxing the horizon to the
  achievable one, against reporting only.
  - _Research 2026-10-25:_ supported: reset rules differ (Claude weekly at a fixed account time, Codex weekly from the first request after a reset, Gemini API keys at Pacific midnight), and off-schedule resets happen ([S4](#mas-research)).
- Admission applied to the alternates of a runtime re-bind, with the least-load fail-open.
- A 2-day default horizon, and an overdue boost of 20 saturating in 24 hours.
- The `burn_hint` clamp (one fifth of the proxy's own 0.9 burn for the stratum) as the limit on a
  device's influence.
- The gate hysteresis (closed state, its release conditions), against a stateless threshold.
- The rule that a lower reading replaces the used-share maximum after 30 minutes and a
  confirmation, against never lowering it within a window (safe, but it can idle an account after
  a credit).
  - _Research 2026-10-25:_ supported for Claude: a limit reset restores the five-hour or the weekly limit and keeps the weekly schedule, so the share falls with the same reset instant (official, 2026-09-22). A Codex reset probably moves the instant and takes the normal new-window path.
- Strict class order in the queue (mandatory scheduled work first, no backfill across classes),
  against one queue ordered by age. _Decided 2026-11-14 (OD-12): backfill allowed across classes._
- Admission on the 5-hour window alone, against generalizing it to every window of 24 hours or
  less ([question 32](#data-contract-questions-for-account-limits)). _Decided 2026-11-14 (OD-5): generalized._
  - _Research 2026-10-25:_ evidence favors generalizing: Gemini binds on a daily and a per-minute window, xAI and API keys on per-minute windows, and Codex Pro has no five-hour limit currently ([C5](#mas-research)).
- Subtracting $(n_{\text{sel}}-1)\,\hat E_{0.9}$ (visible sites), or splitting the budget into
  $1/n_{\text{sel}}$ shares (invisible sites), against a single admission owner that serializes
  them.
- Entitlement gating (`MAS-AREQ6`): an automated launch whose only candidates are `unknown` is
  deferred and reported rather than launched with a flag after the bound (`MAS-INV6` launches after
  the bound), against launching on the best last-known account after the bound.
  - _Research 2026-10-25:_ the choice stands, but with the ChatGPT claim as the only source `unknown(stale)` would be common; it depends on making a polled source primary ([C1](#mas-research)).
- A named account that is known `not_entitled` proceeds with a warning and is counted as forced,
  against refusing it with the listing.
- A session-affinity binding to a downgraded account is re-bound with an explanation, against
  honoring the affinity (`MAS-INV5`) and letting the provider deny.
- `mode = "enforce"` as the default once approved, against shipping `advise` for one release.
  - _Research 2026-10-25:_ per-provider mode is the safer route: ChatGPT can reach `enforce` first (three sources), Claude after the profile call is verified, Gemini after its tier vocabulary is probed, and xAI and agy stay `not_gated`.
- Total staleness of 72 hours (24 h fresh plus 48 h last-known) and a 6-hour re-read, which also
  fix the detection bound $D$; both rest on experiment X11 and question 39.
  - _Research 2026-10-25:_ the bounds must apply per source: the id-token claim is as old as the access-token lifetime allows (unknown, probe P1), a polled `plan_type` is minutes old ([C1](#mas-research)); the detection bound $D$ rests on the polled sources.
- Whether the interactive measure "zero refusals" of `MAS-AREQ4` also covers a need that no
  account can serve (answered with the listing and the exit status `no_entitled_account`, with
  `--account` always available), against a rule that such a launch must proceed on some account.
- The operator's hand-written never-select directives stay available for reasons that are not a
  plan; an operator who relied on one for a plan reason can delete it once the account is gated.

<a id="mas-operator-decisions"></a>

##### Operator decisions (approved by the operator, 2026-11-14)

Every row below was decided by the operator on 2026-11-14: **approved** as recommended, or **amended and
approved** with the operator's wording and the superseded reason stated in the row. The design text of this
section follows the rows. The recommendations the rows started from were conservative (fail closed: when a
reading is missing the selector keeps the shipped behavior or defers), cheap first (no quota, no money, no extra
dependency until a measurement asks for it) and followed the analysis of this section. `OD-1` to `OD-6` are the
six decisions of the 2026-10-25 research pass ("Needs an operator decision" below); the rest are the earlier open
design choices above and in the [test strategy](Account-Selection-Test-Strategy.md). Live probes stay on hold
whatever is decided here ([probes](#mas-probes)). An approved row decides a number or a rule; the mechanisms and
their numbers stay hypotheses of the [register](#mas-register) until the experiments of
[Experiments](#mas-experiments) validate them.

| ID    | Decision                                                                                                                                                                                                  | Decision (status: approved by the operator, 2026-11-14)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | Rationale                                                                                                                                                                                                                  | If overridden                                                                                                                                                                                                                                                                                                   |
| ----- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| OD-1  | Quota-free reads beyond the usage endpoints join the collectors (`wham/accounts/check`, Claude profile call, xAI `GET /v1/models`, a Gemini model list)                                                   | Approved by the operator 2026-11-14: as recommended (quota-free reads join the collectors one allow-list entry at a time, each only after its probe confirms it spends no model quota).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | Better live plan sources at no cost ([C1](#mas-research)); AL-AREQ11 forbids spending quota                                                                                                                                | No: the claim in the credential stays the plan source, `unknown(stale)` is common and `enforce` waits                                                                                                                                                                                                           |
| OD-2  | May a `credits_only` model count as supply or a candidate                                                                                                                                                 | Approved by the operator 2026-11-14: as recommended (never by default; an explicit per-account, per-model opt-in may allow it later).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | It spends money; `credits_only` is neither supply nor candidate in C2                                                                                                                                                      | Opt-in default: money is spent without a per-use choice, and the reserve plan counts paid supply                                                                                                                                                                                                                |
| OD-3  | Per-request model and usage recording for planner inputs, and the owner of the 90-day demand table                                                                                                        | Approved by the operator 2026-11-14: as recommended: metadata-only recording (model id, token counts, times) for proxied sessions, off when the planner `mode` is `off`; full capture-all stays off; the organization's planner owner owns the table and deletes rows after 90 days daily.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `MAS-CON2` (metadata only); the demand table is already specified as owner-held with a 90-day limit                                                                                                                        | Capture-all on by default: more storage and exposure; no recording: the forecast falls back to project-level priors                                                                                                                                                                                             |
| OD-4  | Catalog policy for plans granting the agent but one smaller model (`free`, `go`)                                                                                                                          | Approved by the operator 2026-11-14: gate by model, not by agent. Codex entitlement stays in `advise` until its plan structure is probed: the one exception to the enforce-at-once rollout of OD-16 and OD-22, because the plan-to-model mapping for Codex is unconfirmed and a wrong exclusion would strand paid accounts.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | Official pricing shows Free and Go include Codex with a narrower set ([S1](#mas-research))                                                                                                                                 | Gate by agent: wrongly excludes accounts that can serve a smaller model                                                                                                                                                                                                                                         |
| OD-5  | Admission on the binding window of 24 hours or less (also resolves "admission on the 5-hour window alone")                                                                                                | Approved by the operator 2026-11-14: admission is generalized to the binding window of 24 hours or less. The operator adds that some providers, and now some Claude Code plan accounts, have **no** 5-hour limit: the gate never invents one and reads the window that binds (rule AL48-SEL, [Credentials-Management.md § AL48-SEL](#al48-sel-account-selection-reads-an-absent-5-hour-limit-account-limits-al52)). An account with no calibrated window keeps the shipped concurrency cap.                                                                                                                                                                                                                                                                                                                                                                                          | Gemini, xAI and API keys bind on other windows; Codex Pro has no five-hour limit ([C5](#mas-research))                                                                                                                     | 5-hour only: accounts without it are unprotected, and `MAS-AREQ2` covers fewer accounts                                                                                                                                                                                                                         |
| OD-6  | Hashed description words as estimator features                                                                                                                                                            | Amended and approved by the operator 2026-11-14: description words are allowed as estimator features, hashing is not required, and embeddings or language models may read them, any model subject to configuration. The default stays `features = "project"` and the operator sets the scope. Superseded reason: the earlier recommendation (project-level features only, and hashed counts in `MAS-CON2`) was made for privacy while the question was open. Operator: "I consider this an open research problem and I don't want to impose any restrictions yet." Text sent to an external model leaves the organization only when the operator configures it.                                                                                                                                                                                                                      | Rationale of the original recommendation: It widens "metadata only" to hashed counts of typed text (`MAS-CON2`); the gain is unmeasured                                                                                    | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: Yes: a keyed hash on the machine that holds the text, the estimator may improve, the privacy surface grows                                                                                                  |
| OD-7  | Reference solver for the regret tests                                                                                                                                                                     | Approved by the operator 2026-11-14: as recommended (the in-repo branch-and-bound only, at most 12 sessions; no mixed-integer solver).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | No new dependency until the small check shows a gap                                                                                                                                                                        | Add the optional test-only solver (HiGHS, skipped where absent) for the 48-session check                                                                                                                                                                                                                        |
| OD-8  | Ceilings: freeze now or ratchet                                                                                                                                                                           | Approved by the operator 2026-11-14: ratchet: the measured 95% bound times 1.25, only downward, set from the first baseline runs.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | The numbers are first guesses; a freeze would encode guesses                                                                                                                                                               | Freeze now: the operator supplies the numbers; early false failures or loose gates                                                                                                                                                                                                                              |
| OD-9  | Two-week metadata-only recording of label reads and denials (P7, X11 inputs)                                                                                                                              | Approved by the operator 2026-11-14: as recommended: status, error type and code, model id and plan label, no message text, 14 days, then delete.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | Replaces synthetic lag levels with data; it is passive and spends nothing                                                                                                                                                  | No: the lag levels of X11 stay synthetic and the bounds of OD-23 stay guesses                                                                                                                                                                                                                                   |
| OD-10 | Hard 5-hour gate: ceiling of 8 concurrent sessions and hysteresis                                                                                                                                         | Amended and approved by the operator 2026-11-14: no fixed concurrency ceiling. The admission rules determine a dynamic cap per account; any hard cap is a very conservative fail-safe, and the shipped cap of 2 stays as the no-telemetry fallback. The closed state with release conditions (hysteresis) stays. Superseded reason: the recommended ceiling of 8. Operator: "We don't need such a cap. The admission rules aim to provide a more dynamically determined cap. If there is a hard cap, it should be very conservative."                                                                                                                                                                                                                                                                                                                                                | Rationale of the original recommendation: The hard filter is the operator's direction (`MAS-INV2`); a stateless threshold flaps                                                                                            | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: Large score weight: breaches are possible; stateless threshold: more admit and deny flips                                                                                                                   |
| OD-11 | Credit-reading rule: when a lower reading replaces the used-share maximum                                                                                                                                 | Amended and approved by the operator 2026-11-14: one provider-neutral rule. Readings are ordered by `observed_at`; within one window the used share does not decrease, so a later reading below the largest seen is lag; a lower reading replaces the maximum only when the largest is older than 30 minutes and a second reading at least 5 minutes after the first confirms it ([data contract](#mas-admission)). Superseded reason: the recommendation applied the replacement to Claude only. Operator: the policy should be roughly the same across providers, handling a provider's correction while guarding against stale reads.                                                                                                                                                                                                                                             | Rationale of the original recommendation: A Claude reset keeps the instant (official, [S4](#mas-research)); a Codex reset probably moves it                                                                                | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: Never lower anywhere: safe but may idle an account after a credit; always lower: may over-admit after a bad reading                                                                                         |
| OD-12 | Strict class order in the queue                                                                                                                                                                           | Approved by the operator 2026-11-14: with **backfill allowed across classes** (operator choice). Superseded reason: the recommended strict class order. A request of a lower class may start while a request of a higher class is blocked; the bounded-bypass guard stays: after 10 bypasses the blocked request reserves the account with the earliest eta.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Rationale of the original recommendation: Predictable and testable; backfill hides starvation                                                                                                                              | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: One queue by age: simpler, but mandatory work can wait behind discretionary work                                                                                                                            |
| OD-13 | Subtract margin, budget shares, or one admission owner                                                                                                                                                    | Approved by the operator 2026-11-14: as recommended: one admission owner serializing the openings where one exists (the planner owner); else subtract $(n_{\text{sel}}-1)\hat E_{0.9}$ at visible sites and use $1/n_{\text{sel}}$ shares at invisible ones.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | The owner removes the over-admission race; the other two are conservative                                                                                                                                                  | Margin or shares only: more idle headroom, no coordination                                                                                                                                                                                                                                                      |
| OD-14 | Hold placement                                                                                                                                                                                            | Approved by the operator 2026-11-14: as recommended: a floor on the account with the latest weekly reset first (it is the account `MAS-AREQ7` drains last, so the two do not conflict), then a pool-level floor with per-account placement.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | The cost argument above; a hold on a late-reset account idles the least                                                                                                                                                    | Spread: more accounts idle, simpler to explain                                                                                                                                                                                                                                                                  |
| OD-15 | Demand estimator                                                                                                                                                                                          | Approved by the operator 2026-11-14: as recommended: lognormal quantile with a backtested $\sigma$, summing per-session 0.9 quantiles in the gate.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Works from the start; the sum bounds the total in neither direction ([§ Five-hour admission](#mas-admission)), so X4 calibrates $\mu$ against $\beta$, with the empirical quantile as its comparator                       | Empirical quantile: needs data the fleet lacks at start                                                                                                                                                                                                                                                         |
| OD-16 | Default mode                                                                                                                                                                                              | Amended and approved by the operator 2026-11-14: **enforce at once** for the 5-hour gate (`five-hour-gate`), the reserve planner (`mode`) and entitlement; no `off` and `advise` ladder. Exceptions: Codex entitlement stays `advise` until probed (OD-4), and reset claims follow OD-32. Superseded reason: the recommended `off`, then `advise` for one release, then `enforce` per provider, meant to let the operator check decisions first; the operator prefers results now.                                                                                                                                                                                                                                                                                                                                                                                                   | Rationale of the original recommendation: Nothing changes until shown; per-provider is the safer route (research)                                                                                                          | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: `advise` or `enforce` at once: sooner value, with unvalidated holds visible or applied                                                                                                                      |
| OD-17 | Approve the `model` hint (and `launch_class`, `deferral_age_ms`, `burn_hint`) in the capture-session opening                                                                                              | Approved by the operator 2026-11-14: all four optional fields (`model`, `launch_class`, `deferral_age_ms`, `burn_hint`), sent only to a proxy host that advertises them; the `burn_hint` clamp stays one fifth of the proxy's own 0.9 burn.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | The proxy rejects unknown fields today; the clamp bounds a forged device ([question 14](#data-contract-questions-for-account-limits))                                                                                      | No hint: the proxy plans without the model, and holds can be placed on the wrong model                                                                                                                                                                                                                          |
| OD-18 | Planner owner                                                                                                                                                                                             | Amended and approved by the operator 2026-11-14: the planner owner is the hub: a fleet always has one, because sessions reach each other through it. An operator-named `planner-owner` remains for a deployment without a hub; never elected. Hub redundancy is specified only for the hosted server's team-sharded active-active topology ([Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md)); nothing says how the planner owner, the limit store and admission behave across the replicas of a fleet hub (the operator: active-active or leader-follower). Until that design exists, the planner owner is the single active hub (issue `2026-11-14-hub-redundancy-for-the-planner-owner-limit-store-and-admission`). Superseded reason: the recommended default of an empty `planner-owner` made each site plan alone.                                       | Rationale of the original recommendation: One owner means one plan per term; empty is the fail-closed shape                                                                                                                | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: Elected owner: needs a consensus design not specified here                                                                                                                                                  |
| OD-19 | Unknown-only candidates: defer or launch after the bound (`MAS-INV6`)                                                                                                                                     | Approved by the operator 2026-11-14: as recommended: defer and report an automated launch, never launch it on an unknown entitlement (`MAS-INV17`); interactive launches are never refused and are told why. `MAS-INV6` is amended in the invariants text to exclude entitlement-unknown from its launch-after-the-bound clause.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `MAS-AREQ6` measure (4) is zero automated launches on unknown; depends on a polled source being primary                                                                                                                    | Launch on the best last-known account after the bound: no stranded work, a wasted launch is possible                                                                                                                                                                                                            |
| OD-20 | A named account known `not_entitled`                                                                                                                                                                      | Approved by the operator 2026-11-14: as recommended: proceed with a warning (`entitlement_override`) and count it forced, for an interactive or an automated launch alike.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `MAS-INV5` and `MAS-AREQ4` keep `--account` available                                                                                                                                                                      | Refuse always: honest, but strands an operator who knows better                                                                                                                                                                                                                                                 |
| OD-21 | Affinity binding to a downgraded account                                                                                                                                                                  | Approved by the operator 2026-11-14: as recommended: re-bind with an explanation (reason `entitlement_lost`); `MAS-INV5` is amended in the invariants text to except a binding that cannot serve.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | A binding that cannot serve is not a preference; the cold cache is the lesser cost                                                                                                                                         | Honor the affinity and let the provider deny: the session fails first                                                                                                                                                                                                                                           |
| OD-22 | Entitlement `mode` (`[credentials.selection.entitlement]`): `enforce` as the first default, or `advise` for one release                                                                                   | Amended and approved by the operator 2026-11-14: entitlement enforces at once, per provider, with Codex staying in `advise` until probed (OD-4). Superseded reason: the recommended `advise` for one release.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | Rationale of the original recommendation: Same as OD-16; the entitlement exclusions are visible before they act                                                                                                            | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: `enforce` at once: exclusions act before their reasons were reviewed                                                                                                                                        |
| OD-23 | Staleness numbers                                                                                                                                                                                         | Approved by the operator 2026-11-14: as recommended: 24 hours fresh plus 48 hours last-known (72 hours total), 6-hour re-read, per source; detection bound $D$ = 6 hours.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Rest on X11 and question 39; the polled sources are minutes old, the claim is days old ([C1](#mas-research))                                                                                                               | Other numbers: a shorter bound excludes more accounts as unknown, a longer one trusts old readings                                                                                                                                                                                                              |
| OD-24 | `MAS-AREQ4` "zero refusals" when no account can serve the need                                                                                                                                            | Approved by the operator 2026-11-14: as recommended: such a launch is answered with the listing and the exit status `no_entitled_account` and is not counted as a refusal; `--account` stays available.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | Launching on an account known unable to serve wastes the launch                                                                                                                                                            | Must proceed on some account: counted as served, and the provider denies                                                                                                                                                                                                                                        |
| OD-25 | Proxy `409 remote_proxy_admission_deferred` to interactive devices                                                                                                                                        | Amended and approved by the operator 2026-11-14: an interactive launch is never refused. When no account passes admission the launcher shows an **interactive gate**: proceed on the least-harmful account with a warning, wait until the eta, or exit. With no terminal (an ACP client, the daemon) the same choice is asked through the client or a daemon notification, and the launch proceeds with the warning only after a timeout. The user's own choice to exit is not a refusal for `MAS-AREQ4`. The proxy answers `remote_proxy_admission_deferred` (`409`) only to a non-interactive opening of a device that advertises it. The `remote_proxy_entitlement_unsatisfied` listing goes only to an `entitlement_aware` device, which offers the choice. Superseded reason: the recommendation bound an interactive opening with no account to a silent least-harmful choice. | Rationale of the original recommendation: `MAS-INV6`: an interactive launch is never refused                                                                                                                               | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: `409` to interactive: breaks `MAS-AREQ4`                                                                                                                                                                    |
| OD-26 | Remaining numeric defaults: 2-day horizon, overdue boost 20 saturating in 24 hours, deadline anchored to the latest reset, admission applied to the alternates of a re-bind with the least-load fail-open | Amended and approved by the operator 2026-11-14: the overdue boost grows exponentially past the N-day target (default 2 days of the 7-day window) and its scale dominates the other score terms, so that it yields the weekly-reset order ([E28](#mas-register)). Superseded reason: the boost of 20 saturating in 24 hours. The 2-day horizon, the deadline anchored to the latest reset and the admission of re-bind alternates with the least-load fail-open stay as written.                                                                                                                                                                                                                                                                                                                                                                                                     | Rationale of the original recommendation: Tuned by X-experiments before `enforce`; they only act with `enforce`                                                                                                            | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: Other values: re-run the experiments that cite them                                                                                                                                                         |
| OD-27 | Operator never-select directives written for a plan reason                                                                                                                                                | Approved by the operator 2026-11-14: as recommended: directives stay available for reasons that are not a plan; an operator who relied on one for a plan reason may delete it once the account is gated.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | Entitlement gating makes the plan reason redundant; other reasons are unchanged                                                                                                                                            | Remove plan-reason directives automatically: surprising edits to operator-written policy                                                                                                                                                                                                                        |
| OD-28 | Does a reset-backed depleted account count as supply, or as a candidate (banked reset credits)                                                                                                            | Approved by the operator 2026-11-14: as recommended, with the value model of the analysis added: supply is counted at the expected value of the stopping rule, not as one restore (hypothesis, see OD-34).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | A credit is capacity only once it is claimed, and the provider still blocks the account until then; counting it as a candidate would route work to a blocked account (`MAS-INV26`)                                         | Candidate-before-claim widens eligibility with an irreversible action behind it; no supply keeps the plan unaware of a restore and returns to the older placeholder (counts 0). Approving this also decides the proposed amendments to the `MAS-AREQ1` and `MAS-AREQ3` measures                                 |
| OD-29 | Who decides to spend a reset                                                                                                                                                                              | Amended and approved by the operator 2026-11-14: after one supervised claim per provider (confirmed by name, its schedule effect recorded), the planner owner claims **automatically** when the gates hold; `auto-claim` defaults to true for Codex ChatGPT logins and can be set false per account; only the claim owner may claim. Superseded reason: the recommended advise-only default. Operator: "I want the system to take advantage of the banked resets automatically."                                                                                                                                                                                                                                                                                                                                                                                                     | Rationale of the original recommendation: The claim is irreversible and perturbs future reset times; Codex itself asks a human to confirm before it consumes (`event_dispatch.rs:1999-2013`)                               | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: Auto for all accounts spends credits without a look and risks a wasted or badly timed claim; operator-only drops the planner's expiry rule and the interactive offer stays the only route                   |
| OD-30 | Gating of the Luna Reserve header `x-openai-codex-luna-reserve: 1` (passive reader versus active path)                                                                                                    | Amended and approved by the operator 2026-11-14: passive reads never send `x-openai-codex-luna-reserve` (`MAS-INV22` stays) and the claim and probe paths do not send it by default (`send-luna-reserve = false`). Luna fallback is a separate user setting, outside the selection design: the proxy strips the header from Codex requests until every OpenAI account is really exhausted and passes it back only if the user's configuration asks for it, and that configuration is consulted when Codex launches. It is recorded as [RLP-AREQ8](Remote-LLM-Proxy.md#rlp-areq8-luna-fallback-is-a-user-setting-the-proxy-applies-only-at-exhaustion) and the issue `2026-11-14-the-proxy-passes-codex-s-luna-reserve-header-before-every-account-is-exhausted`.                                                                                                                     | Rationale of the original recommendation: The provider reserves the header for clients that will apply the reserve and records an experiment exposure when it is sent (`rate_limit_resets.rs:28-32`, `account.rs:310-322`) | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: Sending it from a reader changes provider-side state of an account by reading it; enabling it on the claim path without applying the fallback would record exposure for a feature Agent Harbor does not use |
| OD-31 | Interaction with OD-2: may a claim make a `credits_only` model supply or a candidate                                                                                                                      | Approved by the operator 2026-11-14: as recommended: a claim never makes a `credits_only` model supply or a candidate; a banked reset restores included quota, not paid credit; OD-2's opt-in is unaffected.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | OD-2 keeps money-spending models out by default; a reset is a different resource                                                                                                                                           | Treating a reset as paid credit would let the planner spend it as money; the per-account, per-model opt-in of OD-2 remains the only way in                                                                                                                                                                      |
| OD-32 | Mode ladder for claims (extends OD-16)                                                                                                                                                                    | Amended and approved by the operator 2026-11-14: a separate claim switch (`off`, `advise`, `enforce`). `advise` (dry run: the full decision, nothing sent) applies until the supervised first claim has been recorded; then `enforce` per account with `auto-claim`; no planner claim ever in `off` or `advise` (`MAS-INV23`); an operator-named claim is its own actor, audited, and works in any mode. This is the one place the operator's enforce-at-once choice (OD-16) does not apply, because a claim is irreversible. Superseded reason: the OD-16 ladder.                                                                                                                                                                                                                                                                                                                   | Rationale of the original recommendation: Same safety logic as OD-16; an irreversible action needs its own ladder, and the operator's hand must not be blocked by a mode                                                   | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: If the operator wants even a named claim refused in `off`, the actor table drops the operator row and the claim exists only through the planner                                                             |
| OD-33 | Does the list endpoint `GET .../rate-limit-reset-credits` join the quota-free reads (extends OD-1)                                                                                                        | Approved by the operator 2026-11-14: as recommended: the list endpoint joins the quota-free reads as one allow-list entry, turned on only after probe P4 (still on hold) confirms the read spends no quota and exposes expiry; until then the count comes from the usage body alone.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | AL-AREQ11 forbids spending quota; Codex itself treats the list as best effort and falls back to the count (`account_processor/rate_limit_resets.rs:10-43`)                                                                 | Without the list, expiry is unknown and the use-before-expiry rule cannot act; the list on before the probe risks an unmeasured cost                                                                                                                                                                            |
| OD-34 | Claim thresholds, rate limit and staleness numbers                                                                                                                                                        | Amended and approved by the operator 2026-11-14: claim iff the value $V \ge \theta$ (default 0.25, raised by the stopping rule while later windows remain, 0.10 at the expiry deadline); fresh 6 h, last-known 18 h, minimum interval 24 h, at most 2 claims per day per organization, expiry guard 2 h (latest safe claim: expiry minus 2 h; OpenAI claims then only if $V \ge 0.10$, else the credit is forfeited and reported). All numbers are hypotheses for `X13`. Superseded reason: the 12-hour near-natural-reset rule and the 25% minimum benefit, which had no value test for a late claim.                                                                                                                                                                                                                                                                               | Rationale of the original recommendation: Conservative: few claims, short staleness, a read at claim time; the numbers are guesses to be ratcheted like OD-8                                                               | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: Looser numbers claim more often and risk wasted or perturbing claims; tighter ones forfeit credits (`FM-21`)                                                                                                |
| OD-35 | Provider scope of banked resets                                                                                                                                                                           | Amended and approved by the operator 2026-11-14, Claude amended by the operator 2026-12-10: Codex ChatGPT logins: automatic. Claude full logins: automatic, claimed by the cloud launcher through the `cedar_ember` claim under CLD-AREQ17 (only while cloud work is queued, cloud sessions can be started, the account is at its limit and its natural reset is more than 4 hours away; every claim logged); supply stays 0 for selection. Gemini, xAI, agy and others: none. A provider joins by explicit adapter entry after a probe and an operator decision.                                                                                                                                                                                                                                                                                                                    | Rationale of the original recommendation: Only Codex shows list and consume calls in source; Claude's documented offer is redeemed on the web (question 10); an unknown provider fails closed                              | Overridden by the operator on 2026-11-14 (see the decision). Assessed for the original alternative: Adding Claude on the strength of the A/B command would build on an unverified, possibly experiment-gated feature                                                                                            |

`OD-28` to `OD-35` (decided by the operator 2026-11-14) are the banked-reset decisions of [Banked reset credits](#mas-reset-credits). They extend `OD-1` (quota-free reads, row `OD-33`), `OD-2` (`credits_only`, row `OD-31`), `OD-16` (mode ladder, row `OD-32`) and `OD-18` (the claim owner is the planner owner) without editing those rows.

Cross-reference (account limits AL25, 2026-10-25; append-only, no row above is changed): the dashboard's staleness-triggered refresh and its setup-token probe ([Account-Limits-Dashboard.md § Staleness-triggered refresh and the setup-token probe](Account-Limits-Dashboard.md#staleness-triggered-refresh-and-the-setup-token-probe)) are the cadence of the reads `OD-1` admits: a quota-free read that `OD-1` lets join the collectors joins that refresh's active-path chain with no further decision, so the two must be decided as one design. The probe is the only path there that spends quota; its production default is off for the reason `OD-16` starts at `off`, and it records only the limit headers through the proxy capture's parser, which adds nothing to what `OD-3`'s metadata-only recording would hold.

<a id="mas-research"></a>

#### Research findings (2026-10-25)

A desk-research pass over the data contract questions, the open design choices, the known gaps, the
experiments and the design elements. It used only public provider documentation (read on 2026-10-25),
the third-party agent clones in the workspace (`third-party/codex` at `e1c9457c`,
`third-party/gemini-cli` at `76e4d7c04`, both from 2026-10-19 and 2026-10-20) and this repository's own
code and specs at `57e007a8561`. No live account was used, no credential was read and no call was made
with one. Every claim carries an evidence id from the [evidence register](#mas-evidence) and a
confidence: **high** (an official page or code that says it), **medium** (code or an official page that
implies it, or a single observation), **low** (a third-party report or an inference). A provider
statement that could not be confirmed stays marked unverified. The requirements `MAS-AREQ1`..`MAS-AREQ6`
are untouched; no requirement turned out to be unachievable (see "Requirements" below).

**Result.** Of the 47 [data contract questions](#data-contract-questions-for-account-limits), 10 are
ANSWERED (2, 3, 6, 10, 22, 27, 40, 42, 44, 45), 33 are PARTLY answered and 4 are STILL OPEN
(12, 20, 21, 39). A first review moved questions 24 and 31 from ANSWERED to PARTLY: each rests on a
provider rule that is documented for one provider and only medium-low or unstated for another. Most "answered" ones are about what Agent Harbor stores or exposes today, which code
settles; the provider semantics behind them are often only partly settled. The questions that only a
live look at the operator's accounts can settle are turned into the read-only [probes](#mas-probes)
below, read from Prometheus.

##### What research changed in the design

Changes marked **C** are needed for the element to work as written; **S** are advisable.

| ID  | Element                    | Finding                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | Change                                                                                                                                                                                                                                                                                                                                                  |
| --- | -------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| C1  | E21, E22, X11              | The ChatGPT id-token claim is frozen at issue, Codex refreshes the token only when the access token is within 5 minutes of its expiry (after 8 days if the expiry cannot be read), and a refresh answer may carry no id token (EV15). The access-token lifetime was not found (probe P1), so the claim cannot be shown to meet the 6-hour bound $D$, and with $A$ = 24 h and $G$ = 48 h a claim-only account is `unknown(stale)` whenever its token is older than 72 h (FM-16). Better live sources exist at no cost (EV17). | The primary ChatGPT signal is the polled `plan_type` of `wham/usage` and `GET wham/accounts/check`; the claim is the fallback. The fact is stored per source, each with its own `as_of` (questions 37, 45); the state function takes the freshest non-contradicted source; $A$ and $G$ apply per source.                                                |
| C2  | E1, E21, E24               | A model can be reachable only by paying usage credits (Claude Fable and the 1M context, by plan and seat tier) or only after an administrator enables it (ChatGPT Enterprise and Edu, Claude Enterprise) (EV25, EV29). `granted` and `denied` cannot say this.                                                                                                                                                                                                                                                               | Add `access_basis` to the map: `included`, `credits_only`, `admin_enabled`. `credits_only` is neither a candidate nor supply unless the operator opts in (it spends money); `admin_enabled` is `unknown` until a listing or a denial says otherwise.                                                                                                    |
| C3  | E1 (source 2), E21         | An observed denial needs a classifier that does not exist: the fault classifier has no entitlement class, and the recorder keeps no denial (EV1, EV6). The wire shapes are known for ChatGPT, Gemini and the Claude API (EV16, EV20, EV27).                                                                                                                                                                                                                                                                                  | Add an entitlement-denial class with per-provider recognizers (`usage_not_included`, `limit: 0`, plan or organization messages) before the `observed_denial` source is promised; record only status, `type`, `code`, model id and the plan label at the time.                                                                                           |
| C4  | Capacity units, E9         | Subscriptions report percentages only and no served-units series exists (EV2, EV3). Weights differ by model and speed mode (EV22, EV29). One $\hat C_5$ per account is wrong.                                                                                                                                                                                                                                                                                                                                                | Calibrate $\hat C_5$ per `(account, model class, mode)` from served units against the movement of the percentage; until a class is calibrated the gate reads a percent-only window with $\hat C_5 = 100$, in points (operator ruling 2026-11-15, via the campaign manager; earlier: `Unavailable`, the cap). Needs a served-units series (question 12). |
| C5  | E9, E12, AREQ2 reach       | Several providers have no five-hour window or bind on another one: Gemini (daily and per-minute), xAI and API keys (per-minute), Codex Pro (no five-hour limit) (EV21, EV27, EV29, EV31 to EV33).                                                                                                                                                                                                                                                                                                                            | Generalize admission and achievability to the **binding window of 24 hours or less** read from observations (the open design choice on admission windows, now supported by evidence). Never hard-code a window structure per plan: it changes (EV30).                                                                                                   |
| S1  | Catalog fixture            | Official Codex pricing (EV29) says Free and Go include Codex with a narrower model set (one model listed, against two for Plus; the page does not call it smaller), and Plus, Pro and Business probably share a model set that differs in limits and speed mode, not in access (Plus verified, Pro and Business medium). The fixture's `free` row (agent `denied`) and `orion-max` for `pro` only are not supported.                                                                                                         | Rewrite the fixture rows to the observed structure: gating is mostly by model for Free and Go and by quantity for the paid plans. The motivating case of `MAS-AREQ6` (a `free` login) then reads as "the plan does not grant the model the need names", not "the agent". The requirement text is untouched.                                             |
| S2  | Label check, catalog       | ChatGPT labels are an enumerated set with aliases and mixed raw values (EV14); Agent Harbor's check rejects uppercase instead of normalizing (EV4); Claude's finer tier lives in `rateLimitTier` (EV12).                                                                                                                                                                                                                                                                                                                     | Lowercase and trim, then check; keep the cap at 32 or more; resolve aliases in the catalog; capture `rateLimitTier` as a second label (it also bounds capacity: Max 5x against 20x).                                                                                                                                                                    |
| S3  | Text of "Why a constraint" | Documents support "a limit hit stalls sessions and a stall longer than the cache lifetime costs a cold re-read", not "a limit hit invalidates caches"; the lifetime depends on agent, plan and sub-agent use, and a real 429 was never measured (EV10, EV22).                                                                                                                                                                                                                                                                | The design text now says so. Revised 2026-10-25: the `MAS-AREQ2` outcome and rationale state the cache mechanism as a hypothesis for the experiment of P8; the high cost of a limit hit (the operator's view) and the measure are unchanged.                                                                                                            |
| S4  | E15, reset rules           | Reset rules differ by provider (question 31). No provider announces resets in advance (question 23). A Claude reset keeps the reset instant; a Codex reset probably moves it (question 24).                                                                                                                                                                                                                                                                                                                                  | Keep the 2-hour off-schedule threshold. Store a per-window reset rule in the catalog. Treat the "announced reset" rule of E15 as a fallback with no real input today. The credit exception of the reading-hygiene rule is justified for Claude.                                                                                                         |
| S5  | Banked tokens              | A Claude reset is redeemable in the web or Desktop UI only and restores the five-hour or the weekly limit (EV24). Codex has list and consume calls (EV17); AL8 does not read the count.                                                                                                                                                                                                                                                                                                                                      | Claude tokens count 0 (now documented, not just unconfirmed). Codex tokens stay 0 until the count is read and a headless redemption is confirmed; redemption is irreversible.                                                                                                                                                                           |
| S6  | Sessions, lineage          | The session row has no model; per-request model and usage exist as `LlmRequest` events only with capture-all (EV7, EV8). Lineage has no entitlement reason.                                                                                                                                                                                                                                                                                                                                                                  | Plan inputs read per-request events (question 6); add the lineage reason `entitlement_lost`; decide whether capture-all is on by default for planner inputs.                                                                                                                                                                                            |
| S7  | E17, protocol              | The capture-session request is closed and no capability advertisement exists (EV9). `409 remote_proxy_admission_deferred` does not exist.                                                                                                                                                                                                                                                                                                                                                                                    | Design unchanged; confirmed as additive protocol work that must ship the advertisement first.                                                                                                                                                                                                                                                           |

**Assumptions upgraded or downgraded.**

- Downgraded: "the id-token claim is a sufficient entitlement signal" (C1); "plan decides model access"
  (C2, S1); "`free` lacks the agent" (S1); "the five-hour window exists and is the one that binds" (C5);
  "a limit hit invalidates prompt caches" (S3); "providers announce resets" (S4); "one capacity
  conversion per account" (C4).
- Upgraded: "a Claude credit keeps the reset instant" (documented); "Claude tokens are not headlessly
  redeemable" (documented); "per-model windows exist for Claude, Codex and Gemini" (code and docs);
  "attribution by the session's proxy credential covers sub-agents" (code, medium); "a Claude setup token
  requires a paid plan" (official), so the `setup-token` catalog row may be marked verified for the agent
  grant.
- Unchanged and still unverified: every xAI and agy entitlement claim; the Gemini tier vocabulary beyond
  three ids; cold-cache behavior across accounts for the ChatGPT plan, Gemini and xAI.

**Requirements.** No requirement is unachievable. Two are narrower than they read: `MAS-AREQ2` protects
only accounts that have a five-hour window and a calibrated capacity (the measure counts such windows),
and `MAS-AREQ6` "for every provider" is met for xAI and agy by `not_gated`, which the design already
says. The model-scarcity driver in practice is the per-model **limit window** (source 3 of the map), not
the plan catalog (source 5), which stays a weak hint (C2, S1).

**Experiments.** `X11` is reshaped: the grid of $A$, $G$ and re-read interval stays, but it now runs per
source with id-token lag levels up to days (the access-token lifetime that bounds it is unknown, P1), and the question "which
source is primary" is answered by C1 on evidence rather than by the experiment. `X12` is partly settled
for the labels (the tables below give the vocabulary to embed) and still needed for the labels the fleet
really shows. `X10` keeps its place: off-schedule resets are real (question 23). `X1` to `X9` are
unchanged. No experiment became unnecessary.

**Needs an operator decision.** Recommended defaults for all of them are in the [consolidated table](#mas-operator-decisions) (`OD-1` to `OD-6` here), all decided by the operator on 2026-11-14, approved or amended.

1. Whether quota-free provider reads beyond the usage endpoints (`wham/accounts/check`, the Claude
   profile call, `GET /v1/models` of an xAI key, a Gemini model list) may join the collectors under
   [AL-AREQ11](Account-Limits-Dashboard.md#al-areq11-collecting-limits-spends-no-model-quota), and be
   added to the collection-mode allow-list.
2. Whether a `credits_only` model may ever count as supply or a candidate (it spends money), and the
   default.
3. Whether per-request model and usage capture (capture-all) is on by default for planner inputs, and who
   owns the 90-day demand table and its pruning (question 7).
4. The catalog policy for a plan that grants an agent but only a narrower model set (`free`, `go`): gate by
   model, and keep Codex in `advise` until the structure is probed.
5. Whether to generalize admission to the binding window (the open design choice on admission windows).
6. Description words (question 16): decided 2026-11-14 (OD-6): allowed, no hashing requirement, configurable.

**Defects found** (verified against the code at `57e007a8561` in review, and filed in `issues/` on
2026-10-25 with the names given):

- **D1** (`issues/2026-10-25-a-codex-usage-not-included-429-is-classified-as-an-account-limit.org`).
  `classify_upstream_fault` reads a Codex 429 `usage_not_included` (the plan lacks Codex) as a
  bare limit (`LimitWithoutReset`, a cached reset, or an overload when the answer carries `Retry-After`),
  because no marker matches it. The wait-out and the
  switcher then treat an entitlement failure as a limit (EV6, EV16).
- **D2** (`issues/2026-10-25-the-account-limits-parsers-never-read-codex-model-and-reset-credit-fields.org`).
  AL8 never reads data the providers send: Codex `normal_model_slug`, `rate_limit_reset_credits` and the
  `x-codex-active-limit` header (EV2, EV16, EV17). _Banked resets (decided 2026-11-14):_ the `rate_limit_reset_credits` part of D2 is the prerequisite of [Banked reset credits](#mas-reset-credits): the parser must read `available_count` as a passive reader, without the reserve header (`MAS-INV22`), and keep its `as_of_ms`. The issue file is not changed here.
- **D3** (`issues/2026-10-25-the-plan-label-check-rejects-uppercase-and-the-id-token-age-is-not-kept.org`).
  The label checks reject uppercase and keep neither the id token's `iat` nor `last_refresh`, so a
  mixed-case claim is silently dropped and a label's age is unknown (EV4, EV15).

<a id="mas-probes"></a>

##### Probes for the manager (read-only except P8, nothing secret printed)

> **Decision (operator, 2026-11-15): the probes read the fleet's Prometheus, not the providers.**
> The fleet's Prometheus keeps 15 days of the exporter's series
> (`ah_llm_proxy_account_window_utilization_ratio`, `_window_reset_timestamp_seconds`,
> `_live_sessions`, `_limited`, `_healthy`, scraped every minute). A probe that Prometheus can answer is
> a read-only PromQL analysis (a script that takes a Prometheus URL and a time range, makes no
> provider call and anonymizes account names); it needs no approval beyond the read. A probe that
> Prometheus cannot answer names the metric the exporter must gain (name, labels, source) as a small
> prerequisite; the collector then records the fact it already reads, so no probe calls a provider.
> **A live provider call remains on hold, pending operator, and no probe makes one in this milestone.
> P8 spends model requests and is NOT approved.** It is also the experiment that would settle the cache
> hypothesis of `MAS-AREQ2`, so that hypothesis stays unmeasured until the operator decides.
> **The Codex series gate every Codex analysis:** until they carry real data (the operator is having it
> fixed; on 2026-11-15 the three Codex weekly utilization series read 0 for their whole retention),
> the Codex rows of P1, P3, P4 and P9 and the claim-effect analysis wait, or fall back to the
> operator's dates, the hub's limit history (AL18) and recorded snapshots.

No probe prints a token, cookie, passphrase, email or identifier, and none calls consume or sends
the reserve header (`MAS-INV22`). Account names in the output are the local registry names; the
scripts replace them by `acct-1`, `acct-2` before the output is shared.

| ID  | Settles               | Probe (source)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| --- | --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| P1  | 4, 33, 39, 43, 45     | _Exporter prerequisite, then Prometheus._ Per Codex login: the stored id token's `iat` and `exp`, its `chatgpt_plan_type`, and the plan the polled usage body and `wham/accounts/check` report, as `ah_llm_proxy_account_plan_info{agent,account,source,plan_type}` and `ah_llm_proxy_account_credential_issued_timestamp_seconds` / `_expiry_timestamp_seconds{agent,account,credential}`. The lag is the time between a plan change showing in one source and another. No live call.                                                                       |
| P2  | 4, 34, 43             | _Exporter prerequisite, then Prometheus._ Per Claude login: `subscriptionType` and `rateLimitTier` from the collector's own profile read as `ah_llm_proxy_account_plan_info{source="oauth_profile",plan_type,tier}`, compared with the stored label. No live call.                                                                                                                                                                                                                                                                                           |
| P3  | 1, 2, 8, 19, 31       | _Prometheus now._ The reset instant of each weekly window reduced to UTC weekday, hour and minute, per account (a fixed weekly instant), and whether `rolling_5h` is absent while an account is idle. Per-model windows are in the `other` bucket; a `kind` and model label on it is an exporter prerequisite.                                                                                                                                                                                                                                               |
| P4  | 1, 11, 19, 24, 26, 31 | _Exporter prerequisite, then Prometheus._ Per Codex login: both windows' length and `reset_at` (the reset series; a `window_seconds` series is a prerequisite), `available_count` as `ah_llm_proxy_account_reset_credits_available{agent,account,source}` (source `usage_body` or `list`), and each credit's status and whether an expiry is present, ids hashed, as `ah_llm_proxy_account_reset_credit_expiry_timestamp_seconds{agent,account,credit}`. The list read is the collector's quota-free read once OD-33 allows it, not a probe. **No consume.** |
| P5  | 1, 31, 32, 36         | _Exporter prerequisite, then Prometheus._ Per Gemini login: `currentTier`, `paidTier` and `allowedTiers` ids as `ah_llm_proxy_account_plan_info`, and one window series per quota bucket with its `resetTime` (the model id and token type as labels). For an API key the model list is `ah_llm_proxy_account_model_info{agent,account,model}`. No live call.                                                                                                                                                                                                |
| P6  | 35                    | _Exporter prerequisite for the xAI model list (`ah_llm_proxy_account_model_info`); the Grok CLI's own account endpoints stay a live call, on hold, pending operator._ Prometheus has only the Grok `per_minute` window today.                                                                                                                                                                                                                                                                                                                                |
| P7  | 5, 41                 | _Exporter prerequisite, then Prometheus, two weeks._ `ah_llm_proxy_requests_total` has only an `outcome` label. A counter `ah_llm_proxy_upstream_errors_total{agent,account,status,error_type,error_code,model,plan}` of every 4xx and 429 through the proxy is the prerequisite. No message text.                                                                                                                                                                                                                                                           |
| P8  | 29                    | **NOT APPROVED; on hold, pending operator. Not read-only: it spends a few small model requests; run it only with the operator's approval.** `just probe-account-cache-affinity` with two real accounts per provider (the existing RAR1 probe). Output: cache read and creation tokens of the first request after a switch.                                                                                                                                                                                                                                   |
| P9  | 23, 24, 31            | _Prometheus now._ For each window the distinct reset instants reduced to UTC weekday and hour, and the count of observations where a fresh window appears (utilization falls to near 0) while the old reset is more than 2 hours away. No account names in the output.                                                                                                                                                                                                                                                                                       |
| P10 | 12                    | _Prometheus, once the proxy host exports the token counter._ For one account for one day: the movement of `utilization_ratio` against the live sessions and the served tokens of `ah_llm_proxy_account_tokens_total{agent,account,plan,direction}` (input, output, cache read, cache creation, counted once per request from its usage record, under the account's priced plan); the residual is background drain.                                                                                                                                           |

**Claim-effect analysis (Prometheus, after the Codex fix).** For each Codex account over the
operator's recollected dates: every utilization fall that is not at the previous `reset_at`, with
the `reset_at` before and after it. A `reset_at` that stays, moves later or moves earlier is
`shift_none`, `shift_later` or `shift_earlier` of experiment `X13`. The operator's first supervised
claim is observed the same way at the exporter's one-minute scrape.

##### Provider structure, as far as documents settle it

Windows, units, reset rules and per-model scope by provider and credential. "Percent only" means the
store holds `used_percent` and no units.

| Provider and credential           | Windows                                                                                                                      | Unit              | Reset rule                                                                             | Per-model windows                       | Evidence            |
| --------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- | ----------------- | -------------------------------------------------------------------------------------- | --------------------------------------- | ------------------- |
| Claude Pro, Max 5x and 20x        | five-hour; weekly (all models); Opus and Sonnet family limits; Max: weekly Fable; usage credits                              | percent only      | weekly: fixed account time; five-hour: every five hours (start rule not stated)        | family limits, yes                      | EV22, EV23, EV24    |
| Claude Team and Enterprise seat   | rolling five-hour and weekly per seat, shared with chat; Standard or Premium seat; usage-based Enterprise has no seat limits | percent only      | not stated                                                                             | as above                                | EV22, EV25          |
| Claude API key, Console           | RPM, ITPM, OTPM per model class; monthly spend cap                                                                           | requests, tokens  | token bucket, continuous; spend cap 00:00 UTC on the 1st                               | model class, yes                        | EV27                |
| ChatGPT Plus and Business (Codex) | five-hour estimate; weekly may apply; credits                                                                                | percent only      | weekly: seven days from the first request after a reset (medium-low); five-hour slides | additional limits per metered feature   | EV17, EV29, EV30    |
| ChatGPT Pro                       | no five-hour limit currently; weekly may apply                                                                               | percent only      | as above                                                                               | as above                                | EV29                |
| ChatGPT Free and Go               | Codex included with a narrower model set; limits not listed                                                                  | not stated        | not stated                                                                             | not stated                              | EV29                |
| ChatGPT Enterprise and Edu        | flexible pricing: credits, no fixed limit; otherwise about Plus per seat                                                     | credits           | not stated                                                                             | not stated                              | EV29                |
| Gemini Code Assist and CLI login  | daily requests per user (1,000, 1,500, 2,000 by tier); per-minute                                                            | requests          | daily reset not stated; the quota API gives `resetTime` per bucket                     | buckets per model (docs: one aggregate) | EV2, EV21, EV32     |
| Gemini API key                    | RPM, TPM, RPD per project per model; spend tiers                                                                             | requests, tokens  | RPD at midnight Pacific                                                                | yes                                     | EV31                |
| xAI API key                       | RPS, TPM per team per model; tiers by cumulative spend                                                                       | requests, tokens  | per second and per minute                                                              | yes                                     | EV33                |
| xAI subscription (Grok login)     | unknown (third-party reports only)                                                                                           | unknown           | unknown                                                                                | unknown                                 | unverified          |
| GitHub Copilot, OpenRouter        | monthly premium requests; OpenRouter day, week and month credits                                                             | requests, credits | UTC calendar                                                                           | no                                      | EV2 (code comments) |

**ChatGPT plan labels** (raw values of `chatgpt_plan_type`, lowercased by Codex; EV14): `free`, `go`,
`plus`, `pro`, `prolite`, `promax`, `team`, `self_serve_business_prolite`,
`self_serve_business_usage_based`, `business`, `ent26`, `enterprise_cbp_automation`,
`enterprise_cbp_usage_based`, `enterprise` (alias `hc`), `edu` (alias `education`), `edu_plus`, `edu_pro`,
`sci`, `sci_plus`; an unknown value passes through. The usage payload also knows `guest` and
`free_workspace`. The longest is 31 characters. This list is the vocabulary the embedded catalog must
cover for `X12`; it is a snapshot of one client version, not a contract.

**Plan and model structure** (what the documents say; no model names, which change):

- ChatGPT: Free and Go list one model, where Plus lists two; Plus, Pro and Business share one model set and differ
  in limits and speed mode (a fastest mode on the top Pro tier); Enterprise and Edu get the newest model
  only after an administrator enables it (EV29).
- Claude: the default model depends on plan (and has changed with versions); Fable and the 1M-token
  context of some models draw usage credits on some plans and seat tiers instead of included limits;
  Enterprise administrators can switch models off, Haiku excepted (EV25). Client messages for a model a
  plan lacks exist (EV23).
- Gemini: the tier fixes a daily request count and the CLI chooses the model family (EV21); the free API
  key is Flash-only.

<a id="mas-evidence"></a>

##### Evidence register

Local files are paths in this repository at `57e007a8561` unless marked; web pages were read on
2026-10-25. Confidence as defined above.

| ID   | Source                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | What it establishes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Conf.                                                 |
| ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------- |
| EV1  | `crates/ah-account-limits/src/headers.rs` (`parse_limit_headers` :271, `unified_window` :311, `codex` :602)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | Recorded header families: Anthropic `5h`, `7d`, `7d_oi`, `overage`; Codex `x-<id>-{primary,secondary}-*`; API-key counters. Only numbers, statuses and window names are kept; the request's model and `x-codex-active-limit` are not read.                                                                                                                                                                                                                                                                                                     | high                                                  |
| EV2  | `crates/ah-account-limits/src/bodies.rs` (:670, :905, :1012, :1138)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | AL8 bodies: Claude `five_hour`, `seven_day`, `seven_day_<x>`, `limits[]` model windows; ChatGPT `plan_type` and `additional_rate_limits[]`; Gemini buckets with derived units; `loadCodeAssist` tier (`paidTier.id` else `currentTier.id`). Not parsed: `normal_model_slug`, reset credits.                                                                                                                                                                                                                                                    | high                                                  |
| EV3  | `crates/ah-local-db/migrations/20261021000100_account_limits.up.sql` (:45, :112); `crates/ah-rest-server/src/handlers/account_limits.rs:296`; `crates/ah-rest-api-contract/src/account_limits.rs`                                                                                                                                                                                                                                                                                                                                                                                                                                    | Window rows keyed (org, account, kind, scope) with nullable units; one `plan_tier` per (org, account, device) with `observed_at_ms`; newest-row merge across devices; additive-field precedent.                                                                                                                                                                                                                                                                                                                                                | high                                                  |
| EV4  | `crates/ah-credentials/src/account_limits/facts.rs` (:296, :689, :707); `crates/ah-account-limits/src/api_collectors.rs:352`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Plan from `subscriptionType` else the id-token claim; label check (nonempty, 32 characters at most, `a-z0-9_-`); the JWT is not verified; `iat` not kept; `observed_at_ms` is the read time.                                                                                                                                                                                                                                                                                                                                                   | high                                                  |
| EV5  | `crates/ah-credentials/src/claude.rs:971`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Agent Harbor's Claude refresh preserves the stored `subscriptionType`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | high                                                  |
| EV6  | `crates/ah-credentials/src/limit_reset.rs` (:178, :239)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | Fault classes: auth, overload, time-bounded limit, limit without reset. No entitlement class; `usage_not_included` is in no marker list.                                                                                                                                                                                                                                                                                                                                                                                                       | high                                                  |
| EV7  | `crates/ah-local-db/src/models.rs:850`; `crates/ah-domain-types/src/session_account.rs:38`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | Session row: no model or counts; account binding, lineage reasons, `project_id`, `task_id`, `role`, parents; end statuses.                                                                                                                                                                                                                                                                                                                                                                                                                     | high                                                  |
| EV8  | `crates/ah-domain-types/src/session_event.rs:584`; `crates/ah-local-db/migrations/20261024000600_cache_gap_samples.up.sql`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `LlmRequest` event: per-request model, token usage with cache split, serving account, session-tied flag (capture-all only); `cache_gap_samples`.                                                                                                                                                                                                                                                                                                                                                                                               | high                                                  |
| EV9  | `crates/llm-api-proxy/src/remote/capture.rs:166`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | Closed capture-session request (`ah_session_id`, `agent`, `account`, `associated_account`, `llm_policy`); no capability advertisement; no deferral answer.                                                                                                                                                                                                                                                                                                                                                                                     | high                                                  |
| EV10 | `specs/3rd-Party-Agents/Prompt-Caching.md:310` onward                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | Cache isolation audit of 2026-10-16: documented boundaries, one account per provider measured, same-account prefix sizes, 1-hour lifetime only within included usage.                                                                                                                                                                                                                                                                                                                                                                          | high                                                  |
| EV11 | `specs/Account-Limits-Dashboard.md` (:73 to :88, :512)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | AL17 not built; AL18 retention covers window history only.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | high                                                  |
| EV12 | `specs/LLM-Request-Capture.md:1039`; `specs/Credential-Minting-and-Sync.md:327`; `crates/ah-credentials/src/held_placeholder.rs:153`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | Claude Code calls `GET /api/oauth/profile`, `GET /v1/models`, `/api/organizations/*/model_selector/*`; the profile call rejects a setup token; credential fields `subscriptionType` and `rateLimitTier`. Response schemas not recorded.                                                                                                                                                                                                                                                                                                        | medium-high                                           |
| EV13 | `specs/3rd-Party-Agents/Grok-Build.md` (:786, :1021)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | Grok `auth.json` fields (no plan or tier); `GET /v1/models` at startup.                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | medium                                                |
| EV14 | `third-party/codex/codex-rs/protocol/src/auth.rs:68`; `protocol/src/account.rs`; `codex-backend-openapi-models/src/models/rate_limit_status_payload.rs:97`                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | The ChatGPT plan vocabulary and aliases; unknown values pass through.                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | high                                                  |
| EV15 | `third-party/codex/codex-rs/login/src/auth/manager.rs` (:211, :212, :1734)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | Optional `id_token` in a refresh answer; refresh within 5 minutes of the access token's expiry, or after 8 days only when the expiry cannot be read; `last_refresh` kept.                                                                                                                                                                                                                                                                                                                                                                      | high                                                  |
| EV16 | `third-party/codex/codex-rs/codex-api/src/api_bridge.rs:192` onward; `core/tests/suite/compact.rs:2894`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | 429 `usage_limit_reached` (with `plan_type`, `resets_at`, `limit_window_minutes`, `x-codex-active-limit`), 429 `usage_not_included`, quota codes; a fixture for the unsupported-model 400.                                                                                                                                                                                                                                                                                                                                                     | high; fixture medium                                  |
| EV17 | `third-party/codex/codex-rs/backend-client/src/types.rs:137`; `client.rs` (:399 to :425); `client/rate_limit_resets.rs`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | `wham/accounts/check` lists accounts with their own `plan_type`; `wham/usage` has a required `plan_type`, a reset-credit count and `normal_model_slug`; reset credits can be listed and consumed by API.                                                                                                                                                                                                                                                                                                                                       | high                                                  |
| EV18 | `third-party/codex/codex-rs/model-provider/src/models_identity.rs:14`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | The Codex model catalog is fetched with the account's auth and cached by a digest that includes account and plan (suggests, does not prove, plan-dependence).                                                                                                                                                                                                                                                                                                                                                                                  | medium                                                |
| EV19 | `third-party/gemini-cli/packages/core/src/code_assist/types.ts:150`; `setup.ts:225`; `packages/cli/src/utils/tierUtils.ts:13`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | Tier ids are a subset; `paidTier.id` before `currentTier.id`; Ultra detected by name.                                                                                                                                                                                                                                                                                                                                                                                                                                                          | high                                                  |
| EV20 | `third-party/gemini-cli/packages/core/src/utils/googleQuotaErrors.ts:228`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | Gemini error classes: 404, `QUOTA_EXHAUSTED` versus `RATE_LIMIT_EXCEEDED`, `limit: 0`, `VALIDATION_REQUIRED`.                                                                                                                                                                                                                                                                                                                                                                                                                                  | high                                                  |
| EV21 | `third-party/gemini-cli/docs/resources/quota-and-pricing.md`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Daily request caps by tier and credential; requests, not tokens.                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | high                                                  |
| EV22 | <https://code.claude.com/docs/en/costs>                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | Seat allowance on a rolling five-hour and a weekly window shared with chat; session and weekly limits apply to all models, Opus and Sonnet limits are family-wide; sub-agent requests draw usage.                                                                                                                                                                                                                                                                                                                                              | high                                                  |
| EV23 | <https://code.claude.com/docs/en/errors>                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | Limit messages (session, weekly, Opus, Sonnet, spend variants) with reset times; a 529 is an overload and not a usage limit; plan or organization model messages (HTTP status not stated).                                                                                                                                                                                                                                                                                                                                                     | high                                                  |
| EV24 | <https://support.claude.com/en/articles/11049741>; <https://support.claude.com/en/articles/11145838>; <https://support.claude.com/en/articles/17007452> (dated 2026-09-22)                                                                                                                                                                                                                                                                                                                                                                                                                                                           | Weekly limit at a fixed account time; five-hour limit resets every five hours; Max-only weekly Fable limit; limit resets are UI-only offers that keep the weekly schedule.                                                                                                                                                                                                                                                                                                                                                                     | high                                                  |
| EV25 | <https://code.claude.com/docs/en/model-config>                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | Default model by plan; Fable and 1M context on usage credits by plan and seat; Enterprise admins disable models; managed `availableModels`.                                                                                                                                                                                                                                                                                                                                                                                                    | high                                                  |
| EV26 | <https://code.claude.com/docs/en/authentication>; <https://code.claude.com/docs/en/cli-reference>                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    | `claude setup-token`: one year, paid plan, model requests only; `claude auth status` JSON has `authMethod`; credential storage.                                                                                                                                                                                                                                                                                                                                                                                                                | high                                                  |
| EV27 | <https://platform.claude.com/docs/en/api/errors>; <https://platform.claude.com/docs/en/api/rate-limits>                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | API error types; token bucket with continuous replenishment; per-model-class limits; monthly spend cap resets 00:00 UTC.                                                                                                                                                                                                                                                                                                                                                                                                                       | high                                                  |
| EV28 | <https://github.com/anthropics/claude-code/issues/47647>; <https://github.com/anthropics/claude-code/issues/22247>                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Reports that `subscriptionType` was wrong for some subscribers (April 2026, January 2026); closed. Third-party mirror, no maintainer text.                                                                                                                                                                                                                                                                                                                                                                                                     | low-medium                                            |
| EV29 | <https://learn.chatgpt.com/docs/pricing> (redirect of <https://developers.openai.com/codex/pricing>)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 | Codex on every ChatGPT plan; Free and Go a narrower model set; Plus and Business five-hour estimates; Pro no five-hour limit; Enterprise and Edu admin-enabled newest model; speed-mode multiples.                                                                                                                                                                                                                                                                                                                                             | high                                                  |
| EV30 | <https://help.openai.com/en/articles/20001507> (quoted by a search result; the page returned 403); <https://web.archive.org/web/20261206072712/https://pasqualepillitteri.it/en/news/4783/codex-save-rate-limit-resets>; <https://web.archive.org/web/20261207031330/https://pasqualepillitteri.it/en/news/12697/openai-5-hour-codex-chatgpt-work-limit-plus>                                                                                                                                                                                                                                                                        | Weekly period starts at the first request after a reset, next reset seven days later; a reset restores both windows; saved resets expire after 30 days; provider-wide resets and the five-hour window removal and return in 2026.                                                                                                                                                                                                                                                                                                              | low-medium                                            |
| EV31 | <https://ai.google.dev/gemini-api/docs/rate-limits> (updated 2026-10-15)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | Limits per project, varying by model; RPD resets at midnight Pacific; tiers by spend.                                                                                                                                                                                                                                                                                                                                                                                                                                                          | high                                                  |
| EV32 | <https://docs.cloud.google.com/gemini/docs/quotas> (updated 2026-10-22)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              | Code Assist Standard 1,500 and Enterprise 2,000 requests per user per day, aggregated across models; reset time not stated.                                                                                                                                                                                                                                                                                                                                                                                                                    | high                                                  |
| EV33 | <https://docs.x.ai/developers/rate-limits>; <https://docs.x.ai/developers/rest-api-reference/inference/models>                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | xAI limits per team per model (RPS, TPM), tiers by spend; model listings scoped to the authenticating key. Subscription structure: third-party reports only (unverified).                                                                                                                                                                                                                                                                                                                                                                      | high (API)                                            |
| EV34 | `third-party/codex/codex-rs/` at `e1b9c9457c`: `backend-client/src/client/rate_limit_resets.rs` (:15-154); `backend-client/src/types.rs` (:23-42, :47-49, :105-118); `app-server/src/request_processors/account_processor.rs` (:1175-1190, :1218); `account_processor/rate_limit_resets.rs` (:3-4, :10-173); `app-server-protocol/src/protocol/v2/account.rs` (:310-322, :400-433); `tui/src/chatwidget/{usage.rs,reset_credits.rs}`; `tui/src/app/event_dispatch.rs` (:1999-2065); `tui/src/app/tests/backend_banner_recovery_tests.rs:117`; `specs/LLM-Request-Capture.md` (the `chatgpt.com` refusal of rate-limit reset credits) | Codex has banked reset credits: the usage body carries `available_count`, a list gives per-credit status and expiry, and a consume call with an idempotency id restores the eligible windows and answers `reset`, `nothing_to_reset`, `no_credit` or `already_redeemed`; the reserve header is sent on the usage read only, by reserve-capable clients, never by the passive reader; Codex asks the human to confirm a claim. That a claim restores both windows and moves the weekly schedule is not in the code (operator note, question 24) | high for the code, unverified for the provider effect |

<a id="known-gaps"></a>

### Known Gaps (work in progress)

- **Model access, 5-hour safety and depletion planning (requirements approved by the operator 2026-11-14, design 🚧 proposed, `MAS-AREQ1`..`MAS-AREQ5`)**: the selector does not know which accounts reach which model, can deplete the last account for a scarce model, can hit an account's 5-hour limit by admitting too many fast sessions (which stalls every concurrent session and, after a stall longer than the cache lifetime, forces a cold re-read; research S3), and drains accounts without a target time or a report of whether it is attainable. The outcomes and constraints are [Authoritative Requirements](#mas-areqs); the proposed design, with its hypotheses, experiments and fallbacks, is [Model Access and Reserve Planning](#model-access-and-reserve-planning), and its verification is [Account-Selection-Test-Strategy.md](Account-Selection-Test-Strategy.md).
  Research 2026-10-25 ([findings](#mas-research)): the five-hour window is not universal (C5), capacity
  units must be calibrated per model class and mode (C4), and `access` needs an `access_basis` (C2).

- **Entitlement gating (requirement approved by the operator 2026-11-14, design 🚧 proposed, `MAS-AREQ6`)**: the selector does not read whether an account's current plan grants the agent or the model, so a downgraded or free-plan account can be chosen and a hand-written "never select" directive is the only guard. The outcome is [`MAS-AREQ6`](#mas-areq6); the signal contract, plan catalog, fail-closed rule, escalation and transition handling are [Entitlement gating](#mas-entitlement); capture, storage, refresh and display of the signal belong to account-limits ([data contract questions 33 to 47](#data-contract-questions-for-account-limits)); its verification is the [entitlement section](Account-Selection-Test-Strategy.md#sel-entitlement) of the test strategy.
  Research 2026-10-25 ([findings](#mas-research)): the signal contract is reordered (C1), the catalog
  fixture's `free` row is contradicted (S1), and an entitlement-denial classifier is missing (C3, D1).

- **Expiry-weighted selection (🚧 proposed, `MAS-AREQ7`)**: nothing in the shipped policy orders accounts by weekly reset. `weekly_pressure` is a bounded soft term that `five_hour_risk` can outweigh, the load fallback ignores it, and a configured `default-accounts` entry outranks any score; the fleet's recorded load is flat across days-to-reset ([baseline](#mas-areq7)). The outcome is [`MAS-AREQ7`](#mas-areq7); the design is [Expiry-weighted ordering](#mas-expiry); its milestones are [2026-11-14-Expiry-Weighted-Selection.milestones.org](../milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org).

- **Provider facts that Agent Harbor reads and drops, or misreads (found by the 2026-10-25 research;
  filed in `issues/` the same day)**: a Codex 429 `usage_not_included` is classified as a bare limit (D1);
  AL8 drops `normal_model_slug`, `rate_limit_reset_credits` and `x-codex-active-limit` (D2); the label
  checks reject uppercase and keep neither the id token's `iat` nor `last_refresh` (D3). Details and
  evidence: [research findings](#mas-research).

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
  `round-robin` | `highest-limit` | `balanced`; `auto` is accepted as an alias of
  `balanced`. Has no effect when
  `--account NAME` pins a single account.

- **Multi-slot wiring in `ah review codebase` (shipped)**: with
  `--accounts-strategy auto` (or `accounts.toml`'s
  `selection-strategy = "auto"`) and 2+ active accounts for the agent,
  the per-reviewer launcher loop places one slot per reviewer through the
  launcher's admission-aware selection (the live sessions per account, the
  5-hour and weekly gates, the configured cap; § Five-hour admission, "Every
  binding path") and forwards a distinct `--account-hint NAME` per reviewer,
  which that reviewer's launcher re-checks at its own bind (e.g. 6 reviewers ×
  3 idle accounts at a cap of 2 → 2-2-2). Failures loading the registry are
  non-fatal and degrade gracefully back to the per-launcher single-account
  resolver.

- **`SelectionStrategy::Auto` activation defaults (partly shipped)**: `ah review codebase`
  defaults to `Auto` when no explicit `--account` or `--accounts-strategy` is supplied. Other
  commands still require `--accounts-strategy auto` or `accounts.toml` opt-in; `RoundRobin` and
  `HighestLimit` remain selectable indefinitely.

### Proposed by account-limits AL48: accounts with no 5-hour limit (for the account-selection campaign to adopt)

> **Status:** proposed by the account-limits campaign (milestone AL48, 2026-11-03), for the
> credential-acquisition and account-selection campaign to adopt or reject. Account-limits itself
> changes no selection code
> ([Account-Limits-Dashboard.md § AL-AREQ8](Account-Limits-Dashboard.md#al-areq8-non-goal-changing-the-selection-policy-or-spending-resets)).
> Routing issue:
> `issues/2026-11-03-account-selection-reads-a-verified-ultra-accounts-superseded-five-hour-window.org`.
>
> **Status (operator, 2026-11-04; AL52, 2026-11-05):** implemented by the account-limits campaign
> as milestone AL52 under the rule [AL48-SEL](#al48-sel-account-selection-reads-an-absent-5-hour-limit-account-limits-al52)
> and the conditions agreed with the credential-acquisition campaign. Points 1, 2, 4 (the
> `ah accounts rotate` picker; the `auto` launch path reads the same `score_account`) and 5 are
> implemented as AL48-SEL; of point 3, the cap is row 3 of the AL48-SEL decision table (`OD-40`,
> implemented) and the multi-slot preference waits for row 2, and point 6 (pacing) is not adopted by selection. See
> [As implemented (AL52)](#al48-sel-as-implemented-al52).

**The fact.** Source: the Anthropic @claudeai announcement of 2026-10-30 and secondary reports,
relayed by the operator on 2026-11-03. It has not been verified live.

- Max 20x is renamed Ultra ($200). It has **no 5-hour limit** once the account is verified, which
  Anthropic decides automatically from account and payment history.
- A new or unverified Ultra account keeps a temporary 5-hour cap.
- Max 5x is renamed Max ($100) and keeps its 5-hour cap.
- The weekly caps are unchanged.

The row "Claude Pro, Max 5x and 20x" of
[Provider structure](#mas-research) therefore no longer holds for a verified Ultra account.

**What account-limits now serves.** The store keeps 5-hour-limit marker rows (`window_kind` `other`,
scope `five_hour_limit/api` or `five_hour_limit/page`). An `anthropic` account in the
account-limits list carries `five_hour_limit {state: present | absent | unknown, verified,
evidence}` and `plan {tier: pro | max | ultra | unknown}`. When the state is `absent`, the
account-wide `rolling_5h` row in `account_limit_windows` is **superseded**: it stays in the store,
but it describes a limit that no longer applies. The derivation is
`ah_account_limits::five_hour_limit_state`. A `LimitSnapshotSource` reader can apply it to the
stored rows, or read the served object
([Account-Limits-Dashboard.md § Accounts with no 5-hour limit](Account-Limits-Dashboard.md#accounts-with-no-5-hour-limit-al48-operator-2026-11-03)).

**Proposed for selection.**

1. **Read absent as absent.** For an account whose 5-hour state is `absent`, do not read the
   superseded `rolling_5h` row. Today `five_hour_risk` reads it, and so does the
   [Five-hour admission](#five-hour-admission) stage (`MAS-INV1` / `MAS-INV2`). The 5-hour
   admission constraint does not apply: there is no 5-hour capacity to exhaust, and the stage tests
   the account's weekly window instead (`MAS-AREQ9`). `five_hour_risk`
   is 0 for such an account. An absent limit is not a 0 % window (a fresh window with all its
   capacity) and not a 100 % window (exhausted). It has no 5-hour term at all.
2. **The weekly terms bind alone.** `weekly_pressure`, `new_window_bonus` and the reserve
   planner's weekly inputs are unchanged. They are now the account's only limit.
3. **Prefer it for heavy and parallel work.** A verified Ultra account binds only on its weekly
   limit, so it has more burst capacity than an account capped every five hours. For a heavy or
   multi-slot launch (`select_assignments` with several slots, `ah review codebase`) it is the
   better candidate, as long as its weekly share allows. The concurrency cap that stands in for
   the 5-hour gate (2 per account) may be raised for it.
4. **The two pickers the operator named.**
   - The host-home launch's free-capacity pick: `ah <agent>` with `auto` account resolution, through
     this policy.
   - `ah accounts rotate`'s low-5h and round-robin pick (`pick_claude_account`).

   Both should apply 1 to 3. As it stands, a verified Ultra account's last 5-hour reading, taken
   before verification, would keep ranking it, whatever that reading was.

5. **Unknown stays as today.** `unknown`, including signals that disagree, is read exactly as
   before AL48. Only `absent` changes anything.
6. **Pacing.** For an absent account the account-limits pacing score is computed on the weekly
   window (`pacing.basis: "weekly"`). If selection adopts `ah_account_limits::pacing`, as
   [Account-Limits-Dashboard.md § Pacing](Account-Limits-Dashboard.md#pacing-and-the-underutilization-score)
   proposes, it should call `pacing_with` with the 5-hour state.

### AL48-SEL: account selection reads an absent 5-hour limit (account-limits AL52)

> **Status:** ⚠ Implemented except row 2 (AL52): clauses 1 to 5 are in
> code for `score_account`, the held-limit rule, `ah accounts rotate` and the admission stage;
> row 2 of the decision table awaits the operator; the entitlement leg of clause 3 waits for the
> code of rule 0 (see [As implemented (AL52)](#al48-sel-as-implemented-al52)). Milestone AL52 of the account-limits
> campaign
> ([2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org](../milestones/2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org)),
> decided by the operator on 2026-11-04. The rule below is the decision; the
> [decision table](#al48-sel-decisions) holds what is still proposed. This subsection is
> append-only with respect to the Multi-Account Selection Policy: it edits no `MAS-INV*` wording,
> no row of the [operator decisions](#mas-operator-decisions) table, and no `MAS-AREQ*`.

Serves: MAS-AREQ2 (no 5-hour stall), through the account-limits fact of
[Accounts with no 5-hour limit](Account-Limits-Dashboard.md#accounts-with-no-5-hour-limit-al48-operator-2026-11-03).

**The rule, AL48-SEL.** It is a separately labelled rule of its own. It is independent of, and
taken ahead of, the decisions OD-5 (admission on the binding window of 24 hours or less) and OD-10 (the hard 5-hour gate's ceiling and hysteresis): it holds whichever way they were decided (OD-5 generalized admission and OD-10 dropped the fixed ceiling, both 2026-11-14), and it presupposes neither.

1. **Input.** Each candidate carries its account's 5-hour state, `present`, `absent` or
   `unknown`, derived by `ah_account_limits::five_hour_limit_state` from the stored 5-hour-limit
   markers and the account-wide `rolling_5h` row, the same derivation the account-limits REST
   server serves (`AccountLimits.five_hour_limit` in `crates/ah-credentials`, from the
   `LimitSnapshotSource`). The default is `unknown`.
2. **Order.** AL48-SEL acts after stage 1 of `MAS-INV1` (eligibility: the hard exclusions, the
   named account, affinity, repository policy and tenant scope, and the entitlement exclusion of
   `MAS-AREQ6`, rule 0 of [Integration into selection](#mas-integration)), and after the
   banked-reset rules ([Banked reset credits](#mas-reset-credits): a reset-backed depleted
   account is supply, and a candidate only after its claim completed and a fresh reading shows the
   restored windows). It changes only what the later stages read for a candidate those rules kept.
3. **Never re-admits.** An `absent` state never adds a candidate. An account that stage 1, rule 0,
   the banked-reset rules, the registry status, a back-off, an expired credential, the
   per-account cap or a held limit of another window excludes stays excluded.
4. **Absent.** For a candidate whose state is `absent`, the superseded `rolling_5h` row is not
   read:
   - `five_hour_risk` is 0: an absent limit is not a 0 % window and not a 100 % one, and it has no
     5-hour term at all;
   - the superseded row is no held limit (`AccountLimits::limited_until` and the exhausted-window
     rule leave it out); a held weekly window still excludes the account;
   - the [Five-hour admission](#mas-admission) stage (stage 2 of `MAS-INV1`) tests no 5-hour window
     for it, which it does not have: it tests its other windows of 24 hours or less, and its weekly
     window ([Weekly-window admission](#mas-weekly-admission), `MAS-AREQ9`);
   - `weekly_pressure`, `new_window_bonus` and the reserve planner's weekly inputs are unchanged,
     and are the account's only limit terms;
   - `ah accounts rotate`'s pick (`pick_claude_account`) ranks it on the same terms and reports
     its 5-hour state, not the superseded share.
5. **Present and unknown.** `present`, and `unknown` with either reason (`no_evidence`,
   `signals_disagree`), read exactly as before AL48 (row 1 of the decision table), with two
   exceptions at the admission stage. An account that reports a 5-hour window is gated on its
   weekly window too (`MAS-AREQ9`). An `unknown` account that reports no window of 24 hours or
   less, read or not, and has a weekly reading is gated on its weekly window alone (`MAS-INV31`,
   [Weekly-window admission](#mas-weekly-admission)). An `unknown` account that reports a 5-hour
   window keeps the 5-hour gate even while that window is unread.

<a id="al48-sel-decisions"></a>

**AL48-SEL decisions (row 3 decided by the operator on 2026-11-17 as `OD-40`; rows 1 and 2
proposed — pending operator).** A table of its own, not rows of the MAS operator decisions table.
Approving a row as written is enough; an override names the row. Until row 2 is approved, AL52
keeps today's behaviour for it.

| Row | Decision                                                   | Recommended default (proposed — pending operator)                                                                                                                                                                                                                                 | Why                                                                                                                                                               | Cost of the alternative                                                                                                                                            |
| --- | ---------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 1   | How `unknown` is read                                      | Exactly as before AL48, except that admission also tests its weekly window (`MAS-AREQ9`): the 5-hour window, when there is one, is read as present, and signals that disagree are `unknown`                                                                                       | Absent is a positive verdict; no evidence, or evidence that disagrees, must not lift the 5-hour protection                                                        | Reading `unknown` as absent would drop the 5-hour terms for every account the markers never covered                                                                |
| 2   | Prefer a verified Ultra account for multi-slot launches    | A bounded bonus for an `absent` candidate in a launch of two or more slots (`select_assignments` with several slots, `ah review codebase`), only among the candidates stages 1 to 3 kept and only while its weekly share allows (no bonus once `weekly_pressure` is at its floor) | Its only binding is weekly, so it absorbs a burst that would stall a 5-hour-capped account; bounded, so it never outbids the 5-hour constraint of another account | Without it, parallel work may land on a 5-hour-capped account while a verified one idles; an unbounded bonus would drain the verified account's weekly share first |
| 3   | The per-account concurrency cap of 2 for an absent account | Decided (`OD-40`, operator 2026-11-17): the configured cap of a 5-hour-limited account, 25 on the fleet, for an account reporting a fresh weekly (non-binding) reading and no window of 24 h or less; the weekly gate's fail-safe once `MAS-AREQ9` ships                          | The cap of 2 stood in for a 5-hour gate that these accounts do not have; the weekly gate of `MAS-AREQ9` limits them instead, so the bound can be higher           | A higher bound without the weekly gate would spend weekly share on parallel sessions with no check that they can finish                                            |

Tests: AL52's verification (`test_al52_*` in `crates/ah-credentials`), among them
`test_al52_an_absent_state_never_readmits_an_excluded_account` for clause 3 and
`test_al52_unknown_reads_exactly_as_before_al48` for row 1.

<a id="al48-sel-as-implemented-al52"></a>

**As implemented (AL52, 2026-11-05).**

- **Input (clause 1).** `AccountLimits.five_hour_limit` (`FiveHourLimitState`, default `unknown`)
  in `crates/ah-credentials/src/account_limits/snapshot.rs`, from
  `LimitSnapshotSource::five_hour_limit`. `StoreLimitSnapshots` derives it with
  `ah_account_limits::five_hour_limit_state` over the account's latest `five_hour_limit/api` and
  `five_hour_limit/page` marker rows and its account-wide `rolling_5h` row (with that row's source,
  so a header reading flips an `absent` back only when it is `limited`), the derivation the REST
  server's account view applies. `InMemoryLimitSnapshots::with_five_hour_limit` seeds it; the
  trait's default is `unknown`. `AccountLimits` also carries `limit_reached_beyond_five_hour`, the
  latest held window with the account-wide `rolling_5h` row left out
  (`LimitSnapshotSource::exhausted_window_beyond_five_hour`).
- **Order and never re-admits (clauses 2 and 3).** `score_account` reads the 5-hour state only
  after its exclusions (the hard ones, such as registry status and the per-account cap, and the
  scoring ones, back-off and an expired credential), and `select_assignments_biased` applies the held-limit rule to what it scored. A
  reset-backed depleted account stays held by its weekly window until a fresh reading shows the
  window restored. Rule 0 (`MAS-AREQ6`) and the banked-reset candidate rule have no code in
  `crates/ah-credentials`; when they are built they run before this point, and their leg of
  `test_al52_an_absent_state_never_readmits_an_excluded_account` is added then.
- **Absent (clause 4).** `five_hour_risk_score` is 0 for an `absent` account, including the load
  term of "no telemetry"; `AccountLimits::five_hour_window` returns no row for it;
  `AccountLimits::limited_until` reads `limit_reached_beyond_five_hour`, so the superseded row holds
  nothing and a held weekly window still does. `weekly_pressure` and `new_window_bonus` are
  unchanged. The proxy's reset fallback (`exhausted_window`) and `AccountLimits::usage_window` (the
  cost report, the highest-limit strategy, `ah credentials verify --json`) are not selection
  stages and are unchanged. The admission stage (`gating_window` in
  `crates/ah-credentials/src/admission.rs`) gates an `absent` account on its weekly window.
  The two-window rule of `MAS-AREQ9` (both gates for an account that reports both windows) is not
  built yet: the stage still tests one window per account.
- **`ah accounts rotate` (clause 4).** `pick_claude_account` reports `PickReadings::of` (the
  5-hour share through `five_hour_window`, and the state), and applies the same held-limit rule as
  `select_assignments`: while any scored candidate is free, a held one is listed under `excluded`;
  when every one is held, the one whose limit lifts first ranks first. The text prints
  `no 5h cap` for an absent account (`selected '<name>' (no 5h cap, weekly 10% used)`, and in the
  runners-up); `--json` prints `fiveHour: null` and `fiveHourLimit: "absent"`, and
  `fiveHourLimit` (`present` / `unknown`) for every other account.
- **Present and unknown (clause 5, row 1).** Unchanged: a property test over 256 cases compares
  the scores, held-until times and assignments with the state left at its default.
- **Row 2.** Not built: no multi-slot preference.
- **Row 3 (`OD-40`).** An account with no window of 24 hours or less takes the configured cap
  while its weekly gate decides, and the smaller of it and 2 while the gate is `Unavailable`
  (`concurrency_bound` in `crates/ah-credentials/src/admission.rs`).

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
    accounts (on an executor that enforces the narrowed selection), while sessions carrying prior
    transcript history must never leak previously ingested code to an account forbidden by an
    earlier repository.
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
> restored in place. Not yet: on an executor whose selection is focus-only, `session_policy`
> still drops parked repositories from $\text{RemainingRepos}(S)$ instead of keeping them
> governed and refusing as item 4 says (gap:
> `issues/2026-11-29-on-a-developer-machine-parking-a-repository-unlocks-accounts-its-policy-forbids-while-its-live-checkout-stays-readable.org`).

When a task starts in a multi-repository workspace, it is typically received first by a
[Manager session](Manager-Agent.md), which may reduce the set of repositories in the workspace
(via sub-session `repositories` grants or execution-profile session subsets; see
[Workspace-Repositories.md §Full workspace starting points and session subsets](Workspace-Repositories.md#full-workspace-starting-points-and-session-subsets))
so implementation agents see only the repositories relevant to their work while excluded
repositories are parked in `<session-root>/.ah-parked/<repo-id>` and hidden by the sandbox.

For any session $S$, let:

- $\text{RemainingRepos}(S)$ be the non-empty set of repositories visible in $S$'s active workspace
  view. Parking a repository removes it from this set only where the narrowed selection is
  enforced (`selection_isolation = "enforced"`, a hosted executor). On an executor where the
  selection is a focus aid (`selection_isolation = "focus"`, a developer's own machine), the
  parked repository stays readable at the live checkout, so it stays in
  $\text{RemainingRepos}(S)$ and governs the session
  ([Workspace-Repositories.md § Full workspace starting points and session subsets](Workspace-Repositories.md#full-workspace-starting-points-and-session-subsets));
  and
- $\text{HistoryExposedRepos}(S)$ be the cumulative set of repositories whose code or files have
  already entered $S$'s conversation transcript (empty for a fresh session or a sub-session spawned
  without parent transcript inheritance; inherited from $\text{GovernedRepos}(S_{\text{parent}})$
  when a session is forked, resumed, or seeded with transcript history via `--seed-from` / `--btw`).

Define the session's governed repository set as:
$$\text{GovernedRepos}(S) = \text{RemainingRepos}(S) \cup \text{HistoryExposedRepos}(S)$$

**History exposure, in general.** ✓ (FM2 Spec Changes record 20, approved 2026-12-04 by ZK.) A
session's history exposure is the set of additional permissions it obtained dynamically
while it ran: access to sensitive data resources that are gated on accounts. A
repository is one such resource and a governing data source is another;
$\text{HistoryExposedRepos}(S)$ is the repository part of it, and the rules here apply
to every gated resource the same way. The workspace metadata seeds the session's
exposure record at session start (the repositories the workspace includes, whether the
session's view is a subset of it, and the data sources that govern them); the record
grows during the session through dynamic requests, such as a granted access to a
sensitive resource, and never shrinks. It travels with the session in its `.ahr`
recording (§ Durable Persistence and Lifecycle Preservation), and it decides which
accounts may take the session over when its account pin breaks (§ Session-to-Account
Affinity and Persistence).

**What the record holds, and how it grows.** The workspace facts, the repositories the
workspace includes and whether the session's view is a subset of it, are recorded beside the
exposure set, not in it. A repository the workspace includes and the view parks never
entered the session's context, so it does not narrow which accounts may take the session
over; a Manager in item 3's manifest-only triage mode therefore has an empty
$\text{HistoryExposedRepos}$. The repository part of the exposure set is
$\text{GovernedRepos}(S)$ as defined below, and the rest is every governing data source. The
facts are recorded whether or not any policy layer restricts the workspace. A forked, resumed
or seeded session records the workspace facts of its own launch and inherits its parent's
exposure set. Every writer of the record merges into what it holds: a resource is only ever
added, and the allow-lists derived from the set are only ever narrowed, so no write (a
launch's re-bind, a projection, a fork's inheritance) drops an exposed resource or widens the
accounts the set admits.
_Approved 2026-12-07 by ZK (record 23)._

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
     On a focus-only executor the parked $r_1$ stays readable and governs, so this
     hand-off is refused (item 4).
4. **Fail-closed on empty intersection**: If $\text{EffectiveProviders}(S) = \emptyset$ or no
   configured account satisfies both $\text{EffectiveProviders}(S)$ and
   $\text{EffectiveAccounts}(S)$ (and the session is not a Manager entering manifest-only triage
   mode), session admission **fails closed** with `DisjointRepositoryLlmPolicy`
   (wire code `disjoint-repository-llm-policy`), naming each restricting repository
   $r \in \text{GovernedRepos}(S)$, its allowed set, and the configuration scope/rule that
   introduced the restriction. On an executor whose selection is focus-only, a launch whose
   intersection would be non-empty only with its parked repositories excluded (an
   implementation sub-session over a reduced view) is refused the same way, and the
   diagnosis names the focus-only limit: the parked repositories govern because they stay
   readable, and the launch needs an executor that enforces the selection. This matches the
   path-subset rule of
   [Named-Starting-Points.md → NSP-AREQ11](Named-Starting-Points.md#nsp-areq11-monorepo-path-subsets-are-focus-only-in-version-1).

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
   - This is the wider term: it is not limited to the short questions that
     [Auxiliary LLM Calls](Auxiliary-LLM-Calls.md) specifies.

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

**What the pin is, and when it may break.** ✓ (FM2 Spec Changes record 20, approved
2026-12-04 by ZK.) The session-to-account pin is a performance optimisation, kept for the warm
prompt cache; it is not a permission. It survives every move of the session between
machines (a leadership migration, a resume on another host), and it may be broken when
the pinned account reaches a limit (§ Runtime Credential Switching). When it breaks, in
a rotation of a seeded, a migrated or a local session alike, the session's exposure set
decides which accounts may take it over: an account is eligible only when every resource
in the set permits it. The workspace metadata does not decide this directly; it seeds the
exposure record at session start, and the record grows from there (§ Repository-Scoped
Provider and Account Routing & Restrictions, "History exposure, in general").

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
>   When built, `--seed-from` imports the parent's AHR through
>   `AhrImportCapability` rather than forking through `SessionForker`
>   ([Persistent-Agents.md](Persistent-Agents.md#seeding-a-session)); the
>   seeded session still resolves its account by item 1's affinity rule
>   (approved 2026-11-29 by the operator, relayed by fm-mgr; FM2 Spec Changes
>   record 13).
> - **Resume (item 2).** `ah_local_db::resume_session_account_affinity` moves
>   a `Dormant` session (`paused`, or `stopped` after a daemon/host crash) to
>   `Resuming`, re-binds its persisted account whenever the registry still
>   holds it and the persisted policy permits it (and, for a session that is
>   not `Live`, it is below its concurrency bound and the admission stage
>   does not refuse it), and otherwise falls back strictly inside the
>   persisted policy (the launcher chooses through the admission-aware
>   selection, `credential_selection::select_credential_with_admission`),
>   recording
>   `SessionAccountSwitched(reason = "resume_account_unavailable")`;
>   `mark_resumed_session_live` completes `Resuming` → `Live`. `ah agent start`
>   runs it for every continuation it launches (the REST resume of
>   `Session::deliver`, a crash-restored session, a `switch-os` target) and
>   seeds the proxy's `DynamicCredentialSource.permitted_accounts` with the
>   persisted policy.
> - **Migration (item 3).** See
>   [Session-Leadership-Migration.md](Session-Leadership-Migration.md) step 6.
> - **Passthrough continuation (items 1-2 in remote mode).** A launch whose
>   operator arguments continue an agent conversation (`--resume <id>`, with
>   or without `--fork-session`; `codex exec resume|fork <id>`) is a new AH
>   session with no persisted account. It names the conversation to the
>   remote proxy (`continues_native_session`), which binds it to the account
>   that last served that conversation, read from the requests' own
>   conversation headers
>   ([Remote-LLM-Proxy-Account-Selection.md decision Q119](Remote-LLM-Proxy-Account-Selection.md#decisions)).
>   A fork therefore starts on its parent's account, and a fork of a fork on
>   the same one. A continuation that names no id (`--continue`, a bare
>   `--resume`, `--last`) and a local-mode launch are not covered.

A session's account association is persisted in:

- The `sessions` table (`SessionRecord.associated_account`, `associated_provider`,
  `governed_repositories`, and `effective_allowed_accounts` in
  `crates/ah-local-db/src/models.rs`, backed by SQLite and PostgreSQL migrations);
- The canonical `.ahr` recording stream (recorded in `SessionStarted` metadata and updated via
  `SessionAccountSwitched` events with secret-redacted account labels/fingerprints so replaying an
  `.ahr` archive reconstructs the full account lineage). ✓ The recording also carries the
  session's account handoff (the associated account and provider, the effective allowed
  providers and accounts, and the exposure record), written at session start and whenever it
  changes, so the exposure travels with the session: a leadership migration binds the handoff
  of the flushed recording, and a seed takes it from the recording it imports, with no other
  read of the parent's server (FM2 Spec Changes record 20, approved 2026-12-04 by ZK; it replaces the
  REST read of record 17, approved 2026-12-01;
  [Persistent-Agents.md](Persistent-Agents.md#seeding-a-session));
- The live daemon session registry, which queries active (`Live` / `Resuming`) sessions per account
  to populate `ah_credentials::selection::AccountCandidate.concurrent_sessions` with real live
  counts.

The `associated_account` MUST be preserved across all three session-continuity operations:

1. **Session Forking (`SessionForker`, native CLI forks, ACP `session/fork`, `--btw`, `--seed-from`)**:
   - When a parent session $S_{\text{parent}}$ is forked (via `SessionForker::fork_session`,
     `SessionForker::fork_session_in_place`, `--resume <id> --fork-session`, `codex exec fork`,
     ACP `session/fork`, `ah session prompt --btw`, or `ah session new --seed-from`), the child
     session inherits both $S_{\text{parent}}$'s `associated_account` and its historical taint set
     $\text{HistoryExposedRepos}(S_{\text{fork}}) = \text{GovernedRepos}(S_{\text{parent}})$.
   - Because the fork's conversation history already contains context from
     $\text{GovernedRepos}(S_{\text{parent}})$, the fork's effective policy is the intersection over
     $\text{RemainingRepos}(S_{\text{fork}}) \cup \text{GovernedRepos}(S_{\text{parent}})$.
   - If the inherited `associated_account` is permitted by that combined intersection and is not in
     `AuthFailed`, the fork binds to that exact `associated_account` (without re-running
     unconstrained load balancing) so the fork's first turn hits the parent's warm prompt cache.
     For `--seed-from` that reason does not apply: "Seeding carries knowledge, not the parent's
     cache" ([Persistent-Agents.md](Persistent-Agents.md#seeding-a-session)), so a seeded session's
     first request is a cache write; it still inherits the parent's history exposure and, when
     permitted, its `associated_account` (approved 2026-11-29 by the operator, relayed by fm-mgr;
     FM2 Spec Changes record 13).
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
     persisted `associated_account` has been revoked/removed, is in a rate-limit window where the
     5-hour wait-out rule (below) selects a switch, or — for a session that is not `Live`, whose resume
     is a new binding — is at its concurrency bound or refused by the admission stage
     ([§ Five-hour admission](#mas-admission), "Every binding path") may the resume path rotate to a
     policy-permitted alternate and emit `SessionAccountSwitched`. The alternate is chosen through the
     admission stage; with none that has room, the outcome of `OD-25` applies and may keep the
     persisted account.
3. **Executor Migration (`ah agent command switch-os`)**:
   - When session leadership migrates to another executor
     ([`Session-Leadership-Migration.md`](Session-Leadership-Migration.md)), the handoff metadata
     and flushed `.ahr` stream carry `associated_account`, `associated_provider`,
     `governed_repositories`, and `effective_allowed_accounts`.
     ✓ The handoff the target binds is the one the flushed `.ahr` carries, exposure record
     included (FM2 Spec Changes record 20, approved 2026-12-04 by ZK). The server writes it as a
     `SessionAccountHandoff` event from the session's row, after each account-bearing lifecycle
     event and, when it changed, before a user input, a tool result or a turn's end;
     `ah_rest_api_contract::replay_account_handoff` reconstructs it, and a recording that carries
     none falls back to the session row.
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

   Which of these each agent and version supports is measured with the agent's vanilla
   configuration, and the proposed in-agent shim that switches a session through the agent's own
   login handling is specified, in
   [3rd-Party-Agents/Credential-Switching.md](3rd-Party-Agents/Credential-Switching.md)
   (ACS-AREQ1). The measured selection per agent and version range is data
   (`agent-credential-switching/strategy.toml`, read through
   `ah_credentials::switch_strategy` by the remote proxy's switch
   coordinator). ☐ `AgentSoftware::credential_switching_capability()` below
   predates those measurements and has not been reconciled with them: it
   still classifies Claude Code as a re-reading agent
   (`DynamicCredentialHelper`, the `apiKeyHelper` path that
   [Why not `apiKeyHelper`](#why-not-apikeyhelper) rules out), which the
   2026-10-26 records contradict for a retryable error. It is still not
   reconciled after M1′ was approved (2026-10-28): M1′ runs in remote mode
   through the switch coordinator, which reads the strategy table and not
   this capability, while the capability's `subscription_strategy` selects
   the local mid-session hot swap (`ah_credentials::hot_swap_to_alternate`
   writes Claude Code's serving-token file because of it, pinned by
   `refresh_orchestration_m5`), so changing it changes that local path and
   belongs with the shim's local mode.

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
> (`StallDetector::pause_until`, `AntiHaltingMonitor::pause_for_rate_limit_wait`), which
> the live anti-halting monitor of the session (`LiveAntiHaltingSetup` in `ah-cli`) applies for
> the same wait, so no watchdog concludes a stall while the session waits out a limit.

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

### Account picker

Approved by the operator on 2026-11-12. ☐ Planned (milestone M13 of
[the status-row plan](../milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org);
the WebUI's is M12, [WebUI-PRD.md](WebUI-PRD.md#webui-account-picker)).

The **account picker** is the one place the TUI and the WebUI choose an
account. It is an instance of the TUI's
[picker dialog](TUI-PRD.md#picker-dialog) (TPK-AREQ1 to TPK-AREQ5: fuzzy filter
at the top, arrows, `j`/`k`, `Enter`, `Esc` and mouse clicks, disabled items
with a reason, an optional confirm step), and the WebUI's equivalent has the
same items, order, reasons and confirmation. Its data is the
[`GET /api/v1/account-picker`](REST-Service/API.md#account-picker-items)
answer, so both clients show the same thing.

<a id="accp-areq1"></a>

#### ACCP-AREQ1: The picker lists strategies and accounts, and disables what cannot be chosen

The picker's items are, in this order:

1. **Auto**, one entry per automatic-selection strategy, the default strategy
   first, then `highest-limit` and `round-robin`
   ([ASTR-AREQ1](Remote-LLM-Proxy-Account-Selection.md#astr-areq1), approved by
   the operator on 2026-11-12). The default is `balanced`, titled "Balanced
   (default)": the scored selection of
   [Remote-LLM-Proxy-Account-Selection.md § Which account a session gets](Remote-LLM-Proxy-Account-Selection.md#which-account-a-session-gets).
   Each entry shows the strategy's title and a one-line description.
2. **Every account** of the agent, each showing its name, its plan, its
   **headroom** (the remaining share of its binding window) and its **reset**
   (when that window resets). An account with no reading shows no headroom
   rather than a guess.

An account that is **limited** (a window at its limit) or that **the session's
policy does not permit** (the repository LLM policy,
[RAR-AREQ1](#authoritative-requirements-rar-areq1rar-areq8)) is shown **disabled**
with the reason in words (TPK-AREQ4), as are the session's current account (when
switching) and an account that is signed out, inactive or encrypted. The match
fields are the account's name and plan. _Why_: the operator should see every
account, including why one cannot be used now, instead of wondering where it
went. _Observed_: an account at its 5-hour limit is listed muted with `5-hour
limit, resets in 12m`, and `Enter` on it chooses nothing.

<a id="accp-areq2"></a>

#### ACCP-AREQ2: At launch, an account pins and Auto picks a strategy

The account picker is invoked from the TUI dashboard's advanced launch options
(an **Account** row per agent of the draft, TUI-PRD.md § Advanced Task Launch
Options Modal and Task-Entry-TUI-PRD.md §6.3.5) and from the WebUI's task entry
([WebUI-PRD.md](WebUI-PRD.md#webui-account-picker)). It has no confirm step. For
each agent:

- choosing **an account** pins the launch to it: the launch carries `--account
NAME` (`agents[].settings.account` over REST), which is step 1 of
  [Selection Logic](#account-selection-in-ah-agent-start) and is never switched
  at runtime;
- choosing **an Auto entry** pins nothing: the launch carries `--accounts-strategy
NAME` (`agents[].settings.accountsStrategy`) for `highest-limit` and
  `round-robin`, and omits it for the default strategy `balanced`, so that
  launch is what a launch without `--account` is. `--accounts-strategy auto`
  and `accountsStrategy: "auto"` are accepted as aliases of `balanced`.

The default is the `balanced` Auto entry. The picker disables a limited account,
whereas `--account` on the command line still overrides a limit with a warning
([Current Policy](#current-policy-subject-to-change), rule 3): naming a limited
account at launch is a command-line act. _Why_: the operator can pin a session
to an account, or leave it to the policy, from the screen where they start it.
_Observed_: a launch from the dashboard after choosing `work` runs on `work`
and its session is pinned; after choosing `Balanced (default)` it runs on the
account the policy picks.

<a id="accp-areq3"></a>

#### ACCP-AREQ3: In a running session, the picker is behind Switch Account

The session viewer's account popup has a **Switch Account** button that opens
the picker with the confirm step of TPK-AREQ5
([Session-Viewer-Status-Bar.md § Account popup](Session-Viewer-Status-Bar.md#account-popup),
SVSB-AREQ7); the WebUI's account popup has the same button
([WebUI-PRD.md](WebUI-PRD.md#webui-account-picker)). Choosing an item and
confirming performs the operator-initiated switch
([Remote-LLM-Proxy-Account-Selection.md § Operator-initiated switch](Remote-LLM-Proxy-Account-Selection.md#operator-initiated-switch)).
A session launched with a named account (`pinned`) shows the button disabled
with that reason instead of opening the picker.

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
# Registry directory, relative to the configuration directory (see the note
# below). Unset: $AH_HOME/credentials, else <config dir>/agent-harbor/credentials.
storage-path = "credentials"

# Global encryption defaults (specified, not implemented; see below)
# encryption-enabled = false  # Default encryption for new accounts
# encryption-cipher = "xchacha20-poly1305"  # Default committing AEAD (aes-256-gcm supported where AES-NI is guaranteed)

# Default account selection: the account used for an agent when none is named.
default-accounts = { codex = "work", claude = "personal" }

# default | round-robin | highest-limit | auto
selection-strategy = "default"

[credentials.crypto]
# Argon2id KDF cost parameters of an encrypted account's key
memory-kib = 65536   # 64 MiB
iterations = 3
parallelism = 1
cache-ttl-secs = 900  # how long an unlocked key stays cached

[credentials.auto-verify]
on-start = true      # Verify credentials when Agent Harbor starts
interval = 86400     # Seconds between background checks (unset: none)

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

The keys and their shapes are specified in
[Configuration.md § `[credentials]` Section](Configuration.md#credentials-section),
and the configuration schema rejects any other key in `[credentials]`, failing the
whole file.

**Global encryption defaults are specified but not implemented.**
`encryption-enabled` (default `false`) chooses whether a new account is
encrypted, and `encryption-cipher` its AEAD; an account overrides them with its
own `encrypted` field in `accounts.toml`. The configuration schema does not
accept either key yet, so a file that sets one fails to load. Until they are
implemented, whether an account is encrypted is only its `encrypted` field, set
by `ah credentials encrypt` / `decrypt`.

**A relative `storage-path` is not yet resolved against the configuration
directory.** `ah_credentials::config::CredentialsConfig::storage_dir` uses the
value as given, so a relative path resolves against the process's working
directory. Write an absolute path until the reader conforms
(`issues/2026-10-27-a-relative-credentials-storage-path-resolves-against-the-working-directory.org`).

### TUI Settings

```toml
[tui.credentials]
# Default account selection behavior
default-credentials = "last-used" # other options are `always-ask` and `use-preferred-account`
```

The account selector is the [account picker](#account-picker).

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

### Account-selection algorithms

The selection, admission, forecast and reserve algorithms are verified by the separate strategy in
[Account-Selection-Test-Strategy.md](Account-Selection-Test-Strategy.md) (proposed).

### End-to-End Tests

- **Full workflow**: Create account → Launch task → Verify usage tracking
- **Multi-account scenarios**: Test account switching and selection
- **Health monitoring**: Validate `ah health` output accuracy
