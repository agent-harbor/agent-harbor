# AH CLI: Public Profile

[← Back to CLI Overview](README.md)

---

## Public Profile (`ah profile`)

Commands for the signed-in user's public profile. Under the **CLI Specifications vs. Domain
Specifications Principle**, this document defines invocation syntax, options and terminal
output. What a badge counts, which organizations feed it, its privacy rules and its HTTP
contract are specified in [Public-Telemetry-Badges.md](../Public-Telemetry-Badges.md).

### ah profile badge

```text
ah profile badge [OPTIONS]

DESCRIPTION
  Configure your public telemetry badge, print its README embed snippet and
  export a static copy. Without options, prints the current settings. Every
  setting is off until you turn it on.

OPTIONS
  --enable                       Turn the public badge on (needs a handle)
  --disable                      Turn the public badge off
  --handle <HANDLE>              The handle the badge address names; stored lowercase
  --window <7d|30d|90d>          The window the badge highlights by default
  --theme <dark|light>           The theme the badge uses by default
  --show-project-and-repo-counts Show the active project and repository counts
  --hide-project-and-repo-counts Hide them
  --show-token-counts            Show the LLM token totals
  --hide-token-counts            Hide them
  --show-token-breakdown         Show the cached / input / output token split
  --hide-token-breakdown         Hide it
  --show-agent-families          Show the agent families used
  --hide-agent-families          Hide them
  --show-autonomous-sessions     Show the autonomous session runs
  --hide-autonomous-sessions     Hide them
  --show-prevented-halts         Show the anti-halting recoveries
  --hide-prevented-halts         Hide them
  --show-deep-research           Show the deep-research briefs and providers
  --hide-deep-research           Hide them
  --show-git-throughput          Show commits, pull requests and line deltas
  --hide-git-throughput          Hide them
  --show-codebase-totals         Show the tracked code, documentation and test totals
  --hide-codebase-totals         Hide them
  --orgs                         List the organizations that can feed your badge
  --hide-org <ORG_ID>            Hide an organization from your badge (repeatable)
  --show-org <ORG_ID>            Show a hidden organization again (repeatable)
  --snippet [picture|markdown]   Print the README embed snippet (default: picture)
  --export <PATH>                Write your badge as served now to PATH, atomically
  --json                         Print the settings as JSON instead of the summary
  --server <NAME|URL>            The server, as a catalog name or URL
  --remote-server <NAME|URL>     The server (resolved like --server)
  --api-key <KEY>                API key credential
  --bearer-token <TOKEN>         Bearer token credential
  --team <TEAM>                  Active team id (X-AH-Team)
```

BEHAVIOR:

- **Read, change, replace.** The command reads the settings
  (`GET /api/v1/user/telemetry-badge-config`), applies the options to them and, when that
  changes anything, sends the whole configuration back with the revision it read (`PUT`,
  which replaces it only at that revision; on a `412` the command reads again and re-applies
  its options once, Public-Telemetry-Badges.md § 3). Options that change nothing send nothing. `--show-*` and `--hide-*` of one category conflict, as do
  `--enable` and `--disable`.
- **Refusals before saving.** An enabled badge without a handle, a value of `--handle` that is
  not a handle, one organization given to both `--hide-org` and `--show-org`, and
  `--show-org` of an organization that opted out of badges are refused and nothing is saved,
  not even the other options of the same command. The server's own refusals (a handle another
  user holds is `409`) are reported with its reason, and the command exits non-zero.
- **Output.** The requested output goes to stdout: the snippet (`--snippet`), the organization
  list (`--orgs`), the settings as JSON (`--json`), or, when none of `--snippet`, `--orgs`,
  `--export` or `--json` is given, the settings summary. Status lines (the save and export
  confirmations) go to stderr, so `ah profile badge --snippet >> README.md` appends the
  snippet alone.
- **`--orgs`** prints one row per organization, `ORGANIZATION  STATUS`, the status being
  `included`, `hidden by you` or `opted out by the organization (cannot be shown)`, followed
  by `, no longer a member` for an organization the user had sessions in and has left (its
  sessions still feed the badge unless it is hidden or opted out). _Approved 2026-12-06 by ZK
  (badges M9: `--orgs` marks a former membership)._
- **`--snippet`** prints the snippet of
  [Embed Snippet](../Public-Telemetry-Badges.md#embed-snippet) for the saved handle; it needs a
  handle and notes on stderr when the badge is disabled.
- **`--export <PATH>`** fetches the badge from its public route on the server the command
  talks to, without a `window`, `theme` or `compact` value (so the owner's defaults apply),
  and writes the bytes exactly as served: into a temporary file in PATH's directory, synced,
  then renamed over PATH. A disabled badge exports nothing and PATH is left as it was. The
  directory must exist.

---

[← Back to CLI Overview](README.md)
