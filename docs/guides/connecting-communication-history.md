# Connecting your communication history

Agent Harbor can read your Slack workspaces, your mailboxes (Gmail, Outlook,
any IMAP server), your GitHub and GitLab issues and reviews, and the chat
exports of Telegram, Discord and WhatsApp (and, on a Mac, Apple Messages)
into its encrypted history. Agents you allow
can then search all of it with one command and read clean transcripts,
without ever touching a platform API, a token or a client's files.

This guide covers:

1. [How it works](#how-it-works)
2. [Connecting accounts](#connecting-accounts), per platform
3. [Syncing](#syncing)
4. [Configuring the sources](#configuring-the-sources)
5. [Granting a session access](#granting-a-session-access)
6. [Step-up, budgets and masking](#step-up-budgets-and-masking)
7. [What sandboxes hide](#what-sandboxes-hide)
8. [Limitations](#limitations)

The design is specified in
[Sensitive-Data-Sources.md § History adapters as implemented (SDS9)](../../specs/Sensitive-Data-Sources.md#history-adapters-as-implemented-sds9);
the commands in [CLI/history.md](../../specs/CLI/history.md).

## How it works

- You define each account under `[history-accounts.<name>]` in **your own**
  configuration (`~/.config/agent-harbor/config.toml`). A repository's or a
  workspace's configuration cannot define or change one: it is ignored and
  reported.
- A credential is never written in the configuration. It is a reference,
  `credential = "vault:<name>"`, to a service credential sealed in the
  Agent Harbor vault.
- The **daemon** reads the accounts, outside every sandbox, with the
  credentials it resolves from the vault, and writes the conversations into
  the encrypted history store. A sync starts when you run `ah history sync`.
- The history lands in three sources, one per family:

  | Source     | What                                                                                           |
  | ---------- | ---------------------------------------------------------------------------------------------- |
  | `messages` | Slack, Discord, Telegram, WhatsApp, Apple Messages                                             |
  | `email`    | Gmail, Outlook (Microsoft Graph), any IMAP mailbox                                             |
  | `forums`   | GitHub issues, pull requests with their reviews, discussions; GitLab issues and merge requests |

- Each account is **one partition** of its source, named
  `<platform>:<account id>`, where the id is the platform's own (Slack's
  `<team id>.<user id>`, the mailbox address, GitHub's numeric user id) or,
  for an export, the name you give it. (Planned: on a self-hosted server the name also
  holds the host, `<platform>:<host>:<account id>`.) `ah history sync` prints each
  account's partition.
- Agents read the history only through the daemon (`ah history`, `ah mcp
history`), with the same grants, LLM-account governance, read budgets,
  masking and audit as every other history source.

## Connecting accounts

Seal each API credential into the vault first, then define the account. The
`ah credentials add` command prompts for the secret (or reads
`--secret-file`); never put a token on a command line.

### Slack (user token)

1. Create a Slack app for your own use (<https://api.slack.com/apps>), add
   these **user** token scopes: `channels:history`, `groups:history`,
   `im:history`, `mpim:history`, `channels:read`, `groups:read`, `im:read`,
   `mpim:read`, `users:read`, `files:read`; install it to your workspace and
   copy the user OAuth token (`xoxp-…`).
2. Seal it and define the account:

   ```sh
   ah credentials add --service slack --credential work-slack --kind api_key
   ```

   ```toml
   [history-accounts.work-slack]
   platform = "slack"
   credential = "vault:work-slack"
   # Optional: refuse to sync if the token belongs to another account.
   account = "T0123ABCD.U0456EFGH"
   ```

The adapter reads every conversation you are a member of: channels, private
channels, group and direct messages, with their threads, reactions and the
text of shared text files.

### Slack export

A workspace export (Workspace settings → Import/Export data) works without a
token. Unzip it and point the account at the directory:

```toml
[history-accounts.old-workspace]
platform = "slack-export"
path = "~/Exports/old-workspace"
account = "old-workspace"          # an export has no account id: name it
self-names = ["Your Display Name"] # your messages are marked as yours
```

### Gmail

The credential is either an OAuth access token with the
`https://www.googleapis.com/auth/gmail.readonly` scope, or (better, since an
access token expires within an hour) a refresh-token JSON object that the
daemon exchanges for an access token at each sync:

```json
{ "client_id": "…", "client_secret": "…", "refresh_token": "…" }
```

```sh
ah credentials add --service gmail --credential personal-gmail --kind api_key
```

```toml
[history-accounts.personal-gmail]
platform = "gmail"
credential = "vault:personal-gmail"
```

Every thread is one conversation, its HTML rendered as Markdown and the text
of text attachments kept.

### Outlook and Microsoft 365

Through Microsoft Graph. The credential is an access token with the
`Mail.Read` delegated permission, or (better) a refresh-token JSON object
from an app registration of your own; the daemon exchanges it at the
Microsoft identity platform at each sync:

```json
{
  "client_id": "…",
  "refresh_token": "…",
  "scope": "https://graph.microsoft.com/Mail.Read offline_access"
}
```

```sh
ah credentials add --service outlook --credential work-outlook --kind api_key
```

```toml
[history-accounts.work-outlook]
platform = "outlook"
credential = "vault:work-outlook"
```

Messages are threaded by Graph's conversation id; the partition is your
Graph user id (`outlook:<id>`), labelled with your address.

### IMAP (any provider)

```sh
ah credentials add --service imap --credential work-mail --kind api_key   # the password or app password
```

```toml
[history-accounts.work-mail]
platform = "imap"
host = "imap.mail.example"
port = 993                 # the default: TLS from the first byte
username = "you@mail.example"
credential = "vault:work-mail"
mailboxes = ["INBOX", "Sent"]
```

Mailboxes are opened read-only (`EXAMINE`), so nothing is marked read.
`security = "none"` (plaintext) is accepted only for a server on the loopback
interface, such as a provider's desktop bridge.

### GitHub

Create a personal access token with read access to issues, pull requests
and discussions (a fine-grained token's Issues, Pull requests and
Discussions read permissions, or a classic token's `repo` scope):

```sh
ah credentials add --service github --credential my-github --kind api_key
```

```toml
[history-accounts.my-github]
platform = "github"
credential = "vault:my-github"
# Optional: only these repositories (and their discussions). Without it,
# every issue and pull request you take part in.
repositories = ["owner/repo"]
# GitHub Enterprise Server:
# api-base = "https://github.example.com/api/v3"
```

### GitLab

Create a personal access token with the `read_api` scope. GitLab reads the
projects you name (its API has no listing of the issues you take part in
across projects):

```sh
ah credentials add --service gitlab --credential my-gitlab --kind api_key
```

```toml
[history-accounts.my-gitlab]
platform = "gitlab"
credential = "vault:my-gitlab"
repositories = ["group/project", "group/subgroup/other"]
# A self-managed instance:
# api-base = "https://gitlab.example.com/api/v4"
```

Issues and merge requests are read with their discussions (diff notes name
their file and line; system notes are marked as such).

### Telegram, Discord, WhatsApp exports

- **Telegram**: Telegram Desktop → Settings → Advanced → Export Telegram
  data (or a chat's "Export chat history"), format **JSON**. Point `path` at
  the folder holding `result.json`.
- **Discord**: request your data package (User Settings → Data & Privacy →
  Request all of my data) and unzip it; `path` is the package folder. The
  package holds only the messages you sent. The adapter does not use the
  Discord API with your user token: Discord's terms forbid that.
- **WhatsApp**: a chat's menu → More → Export chat. `path` is a `.txt` file
  or a folder of them (with the media beside them, if you exported it).

```toml
[history-accounts.family-whatsapp]
platform = "whatsapp-export"
path = "~/Exports/WhatsApp"
account = "personal-phone"
self-names = ["Your Name"]

[history-accounts.telegram]
platform = "telegram-export"
path = "~/Exports/Telegram"
account = "personal-telegram"

[history-accounts.discord]
platform = "discord-export"
path = "~/Exports/discord-package"
account = "your-discord-name"
```

Export again later and run `ah history sync`: the new export is merged with
what the history already holds.

### Apple Messages (macOS)

```toml
[history-accounts.imessage]
platform = "apple-messages"
account = "personal-phone"
# path = "~/Library/Messages/chat.db"   # the default
```

The daemon never opens the Messages store itself: a helper process (`ah
history read-apple-messages`) reads it with the hardened read-only open used
for every foreign database. macOS requires the daemon's process to have
**Full Disk Access** (System Settings → Privacy & Security) to read the
store.

## Syncing

```sh
ah history sync                       # every account
ah history sync --account work-slack  # one account
ah history sync --json                # the outcome as JSON
```

The daemon reads `[history-accounts]` (and `[data-sources]`) when it starts:
restart it after adding or changing an account.

Each account reports its partition, the conversations written and whether
it is up to date, or why it failed (`auth` for a refused or expired
credential, `rate-limited` when the platform kept throttling, `malformed`
for data the adapter cannot read). A sync that stops part-way resumes where
it stopped; one that completed continues incrementally from the newest
message it saw. `ah history sync` runs only outside an agent session: it is
yours to start. Every sync is recorded in `ah audit data-sources`.

## Configuring the sources

The three sources take the same keys as every other data source, in the
same `[data-sources.<source>]` tables:

```toml
[data-sources.messages]
agent-access = "granted"                 # never (default) | granted
allowed-accounts = ["claude:work", "custom:home-llm"]  # LLM accounts that may receive it
human-access = "step-up"                 # open | step-up | locked

[data-sources.email]
agent-access = "never"                   # no session may be granted e-mail

[data-sources.forums]
agent-access = "granted"

# A partition narrows its source: the personal WhatsApp history may only go
# to a self-hosted model.
[data-sources."messages:whatsapp:personal-phone"]
allowed-accounts = ["custom:home-llm"]
```

A partition's lists intersect with its source's, so a partition names a subset of
the source's accounts; a partition list with nothing in common with its source
offers the history to no account. A read of a source is judged by the source and
all its partitions together, so with this configuration only `custom:home-llm`
receives `messages`
([Sensitive-Data-Sources.md](../../specs/Sensitive-Data-Sources.md#data-sources-grants-and-routing-as-implemented-sds7)).

`agent-access` defaults to `never`: nothing reaches an agent until your own
configuration offers it. Repository and workspace configuration can only
narrow these keys.

## Granting a session access

A session reads a source only when all three hold: it is **granted** the
source, the source is **offered** to agents (`agent-access = "granted"`),
and the session's **LLM account** is one the source allows.

- In an execution profile: `data-sources = ["messages", "forums"]`.
- For a direct launch: `ah agent start --data-source messages`.

Inside the session:

```sh
ah history sources
ah history search "deploy freeze"           # across every granted source
ah history search budget --source email     # one source
ah history show <conversation id>           # a normalized transcript
ah history thread <conversation id> --message <id>
```

or the `ah mcp history` server's tools. A source the session is not granted
is refused (`403 data-source-not-granted`) and does not appear in search
results.

## Step-up, budgets and masking

- **Masking**: secrets found in the history (API keys, tokens, passwords)
  are masked in everything an agent reads, and in what a human reads unless a
  step-up lifts it.
- **Read budgets** limit how much any one principal reads per hour
  (`read-budget = { sessions-per-hour = 20, snippets-per-hour = 500,
bytes-per-hour = "2MiB" }`).
- **Step-up**: `human-access = "step-up"` makes every human read of the
  source need a recent confirmation (user presence, a passkey or the history
  passphrase; `[step-up]`), and a human past the budget steps up to continue.

## What sandboxes hide

Every sandbox hides the local stores of the mail and chat clients: the
Slack, Discord, Element, Teams and Zulip desktop apps' data, Telegram
Desktop's `tdata`, Signal Desktop's database, WhatsApp's, Apple Messages'
`~/Library/Messages`, Apple Mail's, Outlook's, Thunderbird's, Evolution's,
Geary's, KMail's and Mailspring's mail stores, and `~/Maildir`, including
their Flatpak and Snap installs (Ubuntu's default Thunderbird is a Snap; the
full list is in
`crates/ah-domain-types/src/client_stores.rs`). The exports and stores your
history accounts name (`path`) are hidden too. No profile can un-hide
them: the history is reachable only through the daemon.

## Limitations

- Removing an account from `[history-accounts]` stops its syncs only. What it
  already imported stays in its partition, readable by every session granted
  the source, and no command deletes it yet.
- Background syncing on a schedule is not implemented yet; run `ah history
sync` when you want the history refreshed.
- Signal has no export the adapters can read yet, and Telegram is read from
  its export only (no user-account API client yet). Microsoft Teams, Zulip,
  Matrix and Discourse have no history adapter yet.
- An incremental Slack sync does not see a new reply to a thread whose first
  message is older than the last sync.
- Attachment text is read from text files (plain text, Markdown, CSV, JSON,
  source code, HTML); PDFs, images and office documents keep their name and
  type only.
- WhatsApp exports carry no time zone: their times are read as UTC.
- A message deleted on its platform stays in the history: syncs add and
  update, but do not yet remove what was withdrawn.
- An e-mail is marked as yours when its `From` address is yours, which a
  sender can forge; treat a message you do not recognize with care.
- An e-mail the adapter cannot read (larger than 25 MiB, or broken) is
  skipped with a warning in the daemon's log, so it does not stop the sync.
