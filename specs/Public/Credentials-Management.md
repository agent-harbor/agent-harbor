# Credentials Management

## Summary

The Credentials Management system enables users to maintain multiple accounts for AI agents (Codex, Claude, Cursor, etc.) and seamlessly select appropriate credentials when launching agent sessions. Credentials are securely stored in Agent Harbor's data directory with user-defined labels for easy identification and management.

The system provides:

- **Multi-account support** for each agent type
- **Secure credential storage** with encryption at rest
- **Account selection** during task creation
- **User-selectable credential failover modes** for agents that support rotation (see addendum)
- **Health monitoring** across all accounts
- **Interactive credential acquisition** via specialized CLI commands

## Architecture

### Storage Structure

Credentials are stored in Agent Harbor's standard configuration directory under a dedicated `credentials/` subdirectory (see [Configuration.md](./Configuration.md) for exact paths):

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

Where `{config-dir}` follows Agent Harbor's user configuration directory in the[configuration hierarchy](./Configuration.md) (typically `~/.config/agent-harbor/` on Linux, `$HOME/Library/Application Support/agent-harbor/` on macOS, or `%APPDATA%/agent-harbor/` on Windows).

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
- **Master key derivation**: PBKDF2 from user-provided passphrase when encryption enabled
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

### `ah credentials reauth <account-name>`

Re-acquire credentials for an existing account:

```bash
ah credentials reauth cursor-work
# Launches agent software, user logs in again, updates stored credentials
```

### `ah credentials import <agent> [name]`

Import credentials from the user's system (home directory, keychain, environment variables) without re-authenticating:

```bash
# Import Codex credentials from ~/.codex/auth.json
ah credentials import codex blocksense

# Import Codex from custom location via CODEX_HOME
CODEX_HOME=~/.codex/work ah credentials import codex work

# Import Claude credentials from system keychain (macOS) or config files (Linux)
ah credentials import claude personal

# Import with encryption
ah credentials import --encrypted codex sensitive
```

**Import Sources:**

- **Codex**: Reads from `$CODEX_HOME/auth.json` if set, otherwise `~/.codex/auth.json`
- **Claude**: Reads from macOS Keychain (`claude.ai` entries) or `~/.config/claude/` on Linux
- **Cursor**: Reads from Cursor's SQLite database in the application data directory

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
- **Master key management**: PBKDF2-derived keys with configurable rounds per encrypted account
- **Interactive unlock**: Encrypted accounts require passphrase entry on first use per session
- **Key rotation**: Support for credential re-encryption with new keys for individual accounts
- **Memory safety**: Credentials decrypted only in memory, zeroed after use. When credentials are written to disk to provision agent sessions, we make sure to properly clean them up at the end of the session.

### Access Control

- **File permissions**: Credential files readable only by owner
- **Audit logging**: Track credential access and usage
- **Expiration handling**: Automatic cleanup of expired sessions

### Credential Acquisition Security

- **Isolated execution**: Agent software runs in temporary directories
- **Network monitoring**: Detect and prevent credential exfiltration
- **Session cleanup**: Ensure no persistent credential storage in temp directories
- **Validation**: Verify acquired credentials before storage

## Configuration

### Credential Storage Settings

Credential storage configuration follows Agent Harbor's standard [configuration hierarchy](./Configuration.md):

```toml
[credentials]
# Storage location (relative to config directory)
storage-path = "credentials"

# Global encryption defaults (optional)
encryption-enabled = false  # Default encryption for new accounts
encryption-cipher = "aes-256-gcm"  # Default cipher for encryption
pbkdf2-iterations = 100000

# Auto-verification settings
auto-verify-interval = "24h"  # Check credential validity periodically
auto-verify-on-start = true  # Verify credentials when Agent Harbor starts

# Default account selection
default-accounts = [
  { agent = "codex", account = "work" },
  { agent = "claude", account = "personal" },
]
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

## Addendum: Native-Agent Restart Failover

This addendum extends the existing credential rotation design for Claude Code and Codex subscription sessions. The goal is to support failover without proxying first-party subscription traffic: AH supervises the native agent process, detects an eligible usage-limit message, provisions the next same-agent credential, transplants the native session state into the new credential home, and starts the same agent in its native resume/continue path.

The failover mode remains user-configurable per agent/auth mode:

- `native-restart`: restart the native agent against a transplanted native session state. This is the default for Claude Code and Codex subscription credentials.
- `proxy-switch`: use `llm-api-proxy` credential switching where the user has selected a proxy-compatible integration.
- `disabled`: do not automatically rotate credentials mid-session.

For Claude Code and Codex subscription credentials, `proxy-switch` is allowed only through explicit configuration with `acknowledge-subscription-proxy-risk = true`. AH should reject that override without the acknowledgement and surface a TUI warning when the risky mode is active.

```toml
[credentials]
failover-mode = "native-restart" # disabled|native-restart|proxy-switch
proxy-auto-switch = false

[[credentials.failover-overrides]]
agent = "claude"
auth-mode = "oauth_subscription"
mode = "proxy-switch"
acknowledge-subscription-proxy-risk = true
acknowledged-by = "user"
acknowledged-at = "2026-04-28T00:00:00Z"
```

### Supported Agents and Context Files

v1 is macOS-first and same-agent only: Claude→Claude and Codex→Codex. Cross-agent failover, such as Claude→Codex, is out of scope.

Claude Code session context:

- Process metadata: `~/.claude/sessions/<pid>.json`
- Transcript: `~/.claude/projects/<cwd-slug>/<sessionId>.jsonl`
- Optional companion state for diagnostics: `session-env/`, `file-history/`, `todos/`, and `tasks/`

Codex session context:

- Transcript: `~/.codex/sessions/YYYY/MM/DD/rollout-<ISO-timestamp>-<session-uuid>.jsonl`
- The first `session_meta` record contains cwd/session metadata.
- Native telemetry appears in `event_msg` records where `payload.type = "token_count"` and may include `rate_limits.primary`, `rate_limits.secondary`, `rate_limits.credits`, and `rate_limits.plan_type`.
- The supervised process's open rollout file is the primary discovery path; newest-file heuristics are diagnostic fallbacks only.

### Eligible Limit Signals

Claude failover triggers only on these Usage limits messages:

- `You've hit your session limit`
- `You've hit your weekly limit`
- `You've hit your Opus limit`
- `API Error: Request rejected (429)`
- `Credit balance is too low`

`API Error: Server is temporarily limiting requests` is explicitly excluded because Claude's guide says it is not tied to the user's plan quota. Auth, network, context-window, server overload, model availability, and tool execution errors must not trigger credential failover.

Codex failover is gated by native usage telemetry. AH parses the latest Codex `token_count.rate_limits` events from the supervised rollout file and updates cached per-account telemetry during the session. A Codex error can trigger failover only when the latest native telemetry shows the account is exhausted or effectively exhausted, such as primary or secondary usage at the configured exhaustion threshold, or credits unavailable/empty when credits are required. Unknown 401/403/429-shaped text is not enough.

If Codex telemetry is stale or unavailable, AH treats the event as ambiguous and surfaces it instead of rotating accounts. Direct calls to internal ChatGPT/Codex backend usage endpoints are out of scope for the default native failover path unless the user explicitly opts into an integration that uses those endpoints.

### Native Session Transplant

The primary v1 path must not paste the entire old transcript as a new user prompt. That approach is brittle for exactly the long coding sessions where failover matters, because the old local transcript can exceed the restarted agent's input/request limits even when the agent could have resumed its own compacted session state.

Instead, AH transplants the native session state into the new credential home and asks the native agent to resume or continue that session. The transplant preserves the provider agent's own transcript format and any native compaction records. AH may rewrite only the minimal fields required for the resumed process to own the session safely, such as process metadata, home-relative paths, or a synthetic continuation session id. AH must not summarize, compact, reinterpret, or drop transcript entries.

Implementation must verify the actual resume mechanism for each agent before shipping:

- Claude Code: transplant the project transcript and companion per-session directories into the new `CLAUDE_HOME`, then launch through Claude's native resume/continue affordance for that session.
- Codex: transplant the rollout JSONL into the new `CODEX_HOME` session tree and launch through Codex's native rollout resume path.

If native transplant or resume fails, AH falls back to prompt-based full transcript injection. If that fallback also fails, including when the transcript is too large, AH stops and surfaces a recoverable failover error rather than summarizing. The error must include the exhausted account, attempted next account, transplant/resume failure reason, prompt-injection failure reason, and preserved session/transcript paths so the user can retry manually.

### AH-Aware Native Resume

Native agent resume hints are not sufficient once AH account isolation and failover are involved. A first-party CLI may print a command such as `claude --resume <session-id>`, but that command searches the caller's current native home. AH runs each stored account under an isolated account home, so a plain shell resume may look in the user's global `~/.claude` or `~/.codex` directory instead of the account home that owns the session.

Failover adds another complication: after Claude→Claude or Codex→Codex restart failover, the visible original session id may refer to the exhausted source account's transcript, while the useful continuation may have been transplanted and resumed under the target account home. Users need an AH command that resolves the correct account home and continuation target without requiring manual `HOME=...` reconstruction.

Add:

```bash
ah agent resume \
  --agent claude \
  --account work \
  <session-id>
```

The command should also support lookup without an explicit account when the session id is unique:

```bash
ah agent resume --agent claude <session-id>
```

Behavior:

- Resolve the requested native session id against AH-managed account homes before falling back to global native homes.
- Search the native session lineage index written by `ah agent start` and native failover before searching filesystem paths directly.
- If the session was failed over, resume the latest successful continuation account by default, not the exhausted source account.
- Print a clear ambiguity error if the same native session id exists in more than one AH account home and `--account` was omitted.
- Launch the official native agent CLI with the correct isolated home and first-party resume arguments.
- Preserve the working directory recorded for the session unless the user passes an explicit `--working-copy` override.
- Never copy credentials or transcript files during a manual resume unless the user explicitly asks for repair or transplant.
- Emit the exact native command context in verbose/debug output with secrets and token-bearing paths redacted.

The session lineage index should be AH-owned metadata, not a native agent file. It should record:

- AH session id, if available;
- native agent family;
- original user-visible native session id;
- source account;
- source native home;
- source transcript path;
- failover target account, if any;
- target native home;
- target native session id or transcript path after resume, if the native agent creates a new id;
- working directory;
- created/updated timestamps;
- failover reason and reset metadata when known.

The index should be updated at these points:

- initial native session discovery during supervised `ah agent start`;
- native session transplant preparation;
- target account restart;
- successful resumed-session discovery after restart;
- recoverable failure, preserving enough paths for manual inspection.

This command is same-agent only in v1. It does not provide cross-agent context swapping; that belongs to the separate context-bundle workflow.

### Red/Green TDD Path

Each behavior starts as a failing or pending test that demonstrably fails when enabled, then implementation turns that test green:

- `claude_usage_limit_classifier_accepts_only_quota_limits`
- `codex_failover_requires_native_rate_limit_telemetry`
- `subscription_proxy_switch_requires_acknowledgement`
- `native_session_transplant_preserves_resume_state`
- `native_failover_restarts_with_next_same_agent_account`
- `agent_resume_uses_account_home_for_native_session`
- `agent_resume_prefers_failover_target_lineage`

Use a `mock-native-agent` fixture to exercise failover without real provider limits. The fixture writes Claude/Codex-shaped session files into a fake home, emits configured limit messages through controls such as `AH_TEST_AGENT_LIMIT_SIGNAL=claude_session_limit`, writes Codex `token_count.rate_limits` records for telemetry-gated tests, and proves the restarted mock agent loaded the transplanted native session rather than receiving the whole transcript as a first prompt.
