---
title: Account Onboarding — One Capability Descriptor, CLI and WebUI Renderers
status: Draft
last_updated: 2026-11-15
---

# Account Onboarding — One Capability Descriptor, CLI and WebUI Renderers

A human (WebUI or CLI) or an agent (CLI `--json`) adds a provider account in one step, whatever the
provider's auth shape: a pasted API key (MiniMax, Kimi, Z.ai GLM, xAI, Cursor), a Claude
setup-token, a Codex or Grok OAuth login, or a browser session as the fallback. Neither front end
hard-codes any provider's auth. Both render one **capability descriptor** served by the REST layer;
the CLI ships first.

This is a **draft**. The descriptor shape and the CLI verbs are fixed here; probe endpoints marked
UNVERIFIED are hypotheses until a live account on the operator workstation confirms them. Related
documents:
[Hard-Credential-Enrollment-and-Transfer.md](Hard-Credential-Enrollment-and-Transfer.md) §1.2 (the
descriptor this extends),
[Credentials-Management.md](Credentials-Management.md) (account store, RAR routing),
[Subscription-Model.md](Subscription-Model.md) ("Coding-plan providers (key-first)": the recipes this
renders), [Fleet-Account-Repo-Policy.md](Fleet-Account-Repo-Policy.md) (the policy `--only` writes),
[Account-Limits-Dashboard.md](Account-Limits-Dashboard.md) (the Rank-2 collectors the probe reuses).

## Coordination status

- [Credentials-Management.md](Credentials-Management.md) is owned by the credential-acquisition
  campaign. **This spec does not edit it.** `ah accounts` is a front door over the mechanism that
  spec owns (`ah credentials`, the account registry, the vault); it adds no storage of its own.
- The descriptor is specified in
  [Hard-Credential-Enrollment-and-Transfer.md](Hard-Credential-Enrollment-and-Transfer.md) §1.2. The
  change here is **additive** (one new optional list); that spec's fields keep their meaning. The
  owner can adopt a pointer to this section.

| Overlap                 | Today                                                                                                                                     | This spec proposes                                                                                                                                      |
| ----------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Add-account entry point | `ah credentials` verbs per acquisition mechanism                                                                                          | `ah accounts add <provider>` dispatches to them from the descriptor; `ah credentials` stays the lower-level mechanism                                   |
| Key-shaped onboarding   | per-agent one-offs: Amp no-echo prompt (`crates/ah-cli/src/credentials/amp.rs`), env-only keys for cursor/goose/qwen/copilot              | one descriptor-driven `api_key` path; the one-offs stay until they are migrated onto it                                                                 |
| Account standing        | `ah credentials note` (host-local free text, no state); `AccountStatus` has no reason, no `since`, no source; a vault mark with no reason | `ah accounts disable\|enable` record and clear a synced standing (below); `MAS-AREQ8` and `MRP16` own the automatic sources and the selection exclusion |
| Provider catalog        | fanned out over `AgentSoftware`, `ProviderKind`, `LimitProvider`, `canonical_provider`                                                    | unchanged in this spec; the fan-out is recorded as a defect (see "Provider catalog")                                                                    |

## Definitions

- **Provider** — the service an account belongs to (`claude`, `chatgpt`, `grok`, `minimax`, …), as
  the descriptor's canonical key names it. It is not an `AgentSoftware`: a provider's key can be
  consumed by several agents.
- **Onboarding method** — one way to obtain a credential for a provider: what to collect, what kind
  of credential it produces, and where to mint it.
- **Probe** — one authenticated request to the provider, made before sealing, that proves the
  credential works and captures its plan and limit shape when the provider reports one.
- **Seal** — writing the credential into the account registry and the vault
  (`ah_credentials::storage::write_account_credentials`).

## The descriptor extension

`GET /api/v1/login-capabilities/{provider}` (`LoginCapabilitiesResponse`,
`crates/ah-rest-api-contract/src/types.rs`) gains one field, `onboardingMethods`, ordered most
preferred first. It is absent from an older server, and a client reads absence as an empty list.

```json
{
  "provider": "minimax",
  "displayName": "MiniMax",
  "onboardingMethods": [
    {
      "kind": "api_key",
      "credentialKind": "static-key",
      "custody": "shared",
      "preferred": true,
      "label": "Token Plan API key",
      "helpUrl": "https://platform.minimax.io",
      "fields": [
        { "name": "api_key", "label": "API key", "required": true, "secret": true },
        {
          "name": "group_id",
          "label": "Group ID",
          "required": true,
          "secret": false,
          "helpUrl": "https://platform.minimax.io"
        }
      ]
    }
  ]
}
```

Each method declares:

| Field              | Meaning                                                                                                                                                                                                                                                                                                                                                                      |
| ------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `kind`             | `api_key`, `setup_token`, `oauth_device`, `cli_login` or `browser_session`.                                                                                                                                                                                                                                                                                                  |
| `credentialKind`   | The `CredentialKind` it produces (`crates/ah-credentials/src/kind.rs`), stated per method by the catalog, because it depends on the provider: a coding-plan key is `static-key` but a Cursor key is `long-lived-issued-token`, and `codex login` yields a `rotating-token` while Gemini's CLI login yields a `long-lived-issued-token` (Google's refresh token is reusable). |
| `custody`          | `shared` or `executor-scoped`. It is **derived** from `credentialKind` by `CredentialKind::scope()`, never set independently, so the descriptor cannot contradict storage. A front end shows the rotating-token caveat (one live holder per login) when it is `executor-scoped`.                                                                                             |
| `preferred`        | Exactly one method per provider has it; a front end defaults to it.                                                                                                                                                                                                                                                                                                          |
| `label`, `helpUrl` | What the credential is called on the provider's dashboard, and the page that mints it. `helpUrl` is also the target of every re-mint and upgrade message.                                                                                                                                                                                                                    |
| `fields[]`         | The inputs to collect, in display order: `name`, `label`, `required`, `secret`, optional `pattern` (a client-side sanity check only; the probe is the real check) and optional `helpUrl`.                                                                                                                                                                                    |

A **secret** field is read without echo, sent once, and never rendered, logged or returned by any
response. A field that is not secret (MiniMax's `group_id`) is an identifier and may be shown.

### Resilience

- A client parses the descriptor defensively. A method or field `kind` it does not know renders as
  "not supported by this version; use `ah accounts add` or update Agent Harbor", never as a blank
  form.
- An unknown provider gets the default descriptor (no methods, a notice), never an error.
- The coding-plan methods are built from `ah_subscriptions::coding_plan::recipe_for`, so the companion
  fields and dashboard URLs have one source.

## Provider catalog

The canonical keys and the aliases the descriptor accepts:

| Key             | Aliases                             | Methods (preferred first)        |
| --------------- | ----------------------------------- | -------------------------------- |
| `claude`        | `anthropic`                         | `setup_token`, `browser_session` |
| `chatgpt`       | `openai`, `codex`                   | `cli_login`, `browser_session`   |
| `gemini`        | `google`                            | `cli_login`, `browser_session`   |
| `cursor`        |                                     | `api_key`, `browser_session`     |
| `grok`          | `xai`                               | `browser_session`                |
| `kimi`          | `kimi-code`                         | `api_key`                        |
| `kimi-platform` | `moonshot`, `moonshotai`,`kimi-api` | `api_key`                        |
| `zai`           | `glm`, `z.ai`, `zai-coding-plan`    | `api_key`                        |
| `minimax`       |                                     | `api_key` (key + `group_id`)     |

### Moonshot's two Kimi products

Moonshot sells two things whose keys look alike, are minted in different places and are refused by
each other's endpoints. They are **two providers** here, because one recipe cannot describe both:

| Provider        | Product                 | Key minted at                       | Anthropic-compatible base (overseas / China)                              | Usage source                                    |
| --------------- | ----------------------- | ----------------------------------- | ------------------------------------------------------------------------- | ----------------------------------------------- |
| `kimi`          | Kimi Code membership    | `https://www.kimi.com/code/console` | `https://api.kimi.ai/coding` / `https://api.kimi.com/coding`              | none published                                  |
| `kimi-platform` | Kimi API Platform, PAYG | `https://platform.moonshot.ai`      | `https://api.moonshot.ai/anthropic` / `https://api.moonshot.cn/anthropic` | `GET /v1/users/me/balance` (`moonshot.balance`) |

The membership **is** the coding-plan subscription; the platform is pay-as-you-go against a prepaid
balance. `moonshot` and the models.dev id `moonshotai` name the platform, which is what they have
always meant in this codebase, so no stored account changes meaning.

Each is probed where its own key is used (see "Probe-then-seal"). Probing the membership at the
platform's balance endpoint returns 401 and reports a healthy key as invalid; that was the defect
this split fixes.

Kimi, Z.ai and MiniMax are **providers, not agents**. They are not added to `AgentSoftware`, which
enumerates coding-agent binaries. Their keys are sealed as an **OpenCode** account payload keyed by
models.dev provider id (`moonshotai`, `zai-coding-plan`, `minimax`) — and, for the Kimi Code
membership, which models.dev does not list, by the member `kimi-code` — the shape
`crates/ah-credentials/src/account_limits/account_ref.rs` already reads for the AL20 collectors:

```json
{ "minimax": { "type": "api", "key": "<sealed>", "group_id": "<id>" } }
```

Companion fields sit beside the key in the same member. A projection into a consuming agent's own
configuration writes only the members that agent reads.

The **MiniMax provider** stays a provider. MiniMax _also_ ships a first-party coding agent, MiniMax
Code (`mcode`), and that agent **is** an `AgentSoftware` variant (`MinimaxCode`, CLI name
`minimax-code`), because it has its own TUI, ACP server, session store and account login
([3rd-Party-Agents/MiniMax-Code.md](3rd-Party-Agents/MiniMax-Code.md) § Integration Path
Decision). A MiniMax Token Plan key account may therefore be projected into MiniMax Code as well as
into OpenCode; the account payload above does not change.

**Defect (filed with this spec).** A provider is declared across `AgentSoftware`, `ProviderKind`,
`LimitProvider` with its collectors, and the `canonical_provider` / `login_capabilities_for` matrix.
Adding MiniMax touches every one of them. These should collapse into one provider registry that the
descriptor reads; that refactor is out of scope here.

## CLI: `ah accounts`

A new top-level noun, plural like `ah credentials` and `ah browser-profiles`:

```text
ah accounts add <provider> [--label <name>] [--method <kind>]
                [--key-stdin | --key-file <path>] [--group-id <id>]
                [--only <classification[,…]> --scope <layer>]
                [--no-probe] [--json]
ah accounts list [--json]
ah accounts show <label> [--json]
ah accounts remove <label> [--json]
ah accounts disable <label> [--reason <state>] [--detail <text>] [--json]
ah accounts enable <label> [--force] [--from-vault] [--dry-run] [--json]
```

- **`add`** fetches the descriptor (from the local daemon when it runs; from the same pure function
  linked in otherwise) and picks the `preferred` method unless `--method` names another. It prompts
  for exactly the declared fields. Secret fields are read without echo on a terminal.
- **No secret on the command line.** A key comes from the no-echo prompt, `--key-stdin` or
  `--key-file`. There is no `--key` flag, because argv is visible to other users through `ps` and is
  kept in shell history. Non-secret companions have flags (`--group-id`).
- **Idempotent.** Re-adding the same key under the same label succeeds with `"changed": false`. A
  different key under an existing label replaces it only with `--replace`; without it the command
  refuses and names the label.
- **`--json`** prints one object and nothing else on stdout, so an agent can drive the command
  without parsing prose:
  `{ "label", "provider", "method", "credentialKind", "probe": { "status", "plan", "limits" },
"policy", "changed" }`. It never includes a secret.
- **`list`, `show`, `remove`** are thin over the account registry and `ah credentials status` and
  `remove`. They print the provider, the method, the probe status and the policy, never a secret.
- **`--only`** writes an initial account policy in the same command (see "Initial policy").

The `setup_token` method (Claude) is driven by `ah accounts add` itself (milestone OB8):

```text
ah accounts add claude --method setup-token [--label <L>] [--replace] [--claude-bin <PATH>]
                       [--key-stdin | --key-file <FILE>] [--json]
```

Without `--key-stdin`/`--key-file` it **mints** a setup token on this machine. The CLI runs
`claude setup-token` (the operator's terminal and browser) through the library function behind
`ah credentials mint --provider claude` (`mint_claude_setup_token` and `store_minted_account` in
`crates/ah-cli/src/credentials/mint.rs`), so there is one mint implementation. The result is a shared
`LongLivedIssuedToken` account named `<L>` (the provider key by default), sealed in the vault when
the device has one. With `--key-stdin`/`--key-file` it stores a token that was minted elsewhere,
exactly as `POST /api/v1/accounts` does. Rules:

- **Not probed.** A probe spends model quota; `ah credentials verify` or the first use checks the
  token. The `--json` object reports `"probe": {"status": "unverified"}`, `"method": "setup_token"`
  and `"credentialKind": "long-lived-issued-token"`, never the token.
- **Idempotent and `--replace`-aware.** A pasted token already stored under the label changes
  nothing. A minted token is always new, so an occupied label is refused **before a token is
  spent** unless `--replace` is given.
- **Nothing is lost on failure.** A missing `claude`, a failed exit, a Ctrl-C cancellation and a run
  that prints no token each exit non-zero with their own message and store nothing.
- **No token is shown.** The teed `claude setup-token` output keeps the consent URL and replaces the
  token. With `--json` the teed output and the mint's summary go to stderr, so stdout is one object.
- `--only`/`--scope` are refused with this method for now (the policy step is the key path's
  pre-seal step); restrict the account afterwards with `ah policy`.

`cli_login` and `browser_session` methods still point to `ah credentials add` / `import` with the
"do not drive yet" message; `ah accounts` adds no second implementation of them when they are driven.
The same function (`submission_plan`) decides the plan for the CLI and the REST endpoint.

### `ah accounts rotate` (milestone AL38)

```text
ah accounts rotate --home <DIR> [--account <LABEL>] [--dry-run] [--json]
```

Point one Claude Code configuration directory at the least-spent account already in the store. A
**low-level** operation: `--home` is required and has no default, because the command rewrites the
active login of the directory it is given and must never infer one.

It joins three things that exist and re-models none:

- **the pick** is the Multi-Account Selection Policy
  ([Credentials-Management.md](Credentials-Management.md) § Multi-Account Selection Policy) through
  `ah_credentials::selection::score_account`, fed the account-limits store so its weekly-pressure
  and five-hour-risk terms decide what "least spent" means. With no readings the choice rests on
  account health alone, and the command says so;
- **the write** is the store Claude Code reads for that directory
  ([Remote-LLM-Proxy-Placeholder-Logins.md](Remote-LLM-Proxy-Placeholder-Logins.md) § Store): on
  macOS the login Keychain item, **updated in place** so the access list Claude Code created it
  with survives, and only when that item already exists; otherwise the directory's
  `.credentials.json` at mode 0600, replaced atomically with `claudeAiOauth` set and every other
  member (notably `mcpOAuth`) kept;
- **the pickup** is Claude Code's own cross-instance adoption (2.1.286 and later). The command
  signals nothing and restarts nothing.

It mints nothing: the credential written is the selected account's own sealed `claudeAiOauth`. No
login automation, no browser OAuth.

**The credential form decides the mechanism.** A claude.ai login (`claudeAiOauth`) is what the
directory's store holds, so that is what a rotation writes. A `claude setup-token`
(`CLAUDE_CODE_OAUTH_TOKEN`) is **not** of that shape — `ah agent start` refuses to write the bare
token into `.credentials.json` for exactly that reason — and it outranks the stored login anyway
([Remote-LLM-Proxy-Placeholder-Logins.md](Remote-LLM-Proxy-Placeholder-Logins.md) § Precedence). So
a setup-token account is selected and reported with the variable to set, and the directory's login
is left untouched; `--json` says `credentialForm: "setup-token"`, `deliveredBy:
"CLAUDE_CODE_OAUTH_TOKEN"`, `wroteTo: "environment"` and `changed: false`. An already-running
instance does not adopt an environment change, so such an account needs the instance started with
it set. An API key is neither form and is refused: it is presented by the proxy, not by a
configuration directory's login.

`--account <LABEL>` overrides the pick and rotates to exactly that account — a registry name, an
alias, or `claude:<name>`. **The explicit choice wins**: an account the policy would have passed
over, or one the store says is out of quota right now, is still written, each with a warning saying
which. Only an impossible rotation is refused: an account that is not in the registry, is not a
Claude account, is encrypted, or holds no claude.ai login, because there would be nothing to write.
Auto-pick is the default. `--json` reports `selection` (`auto` or `override`), `requestedAccount`
and `selectionWarnings`.

A set `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_AUTH_TOKEN` or `ANTHROPIC_API_KEY` outranks the written
login (that spec's § Precedence), so the rotation would be written and ignored; the command reports
it rather than letting it look as though nothing happened. Rotating to the account already active
is a no-op that says so.

**An account with no 5-hour limit (AL52).** The pick applies rule AL48-SEL of
[Credentials-Management.md](Credentials-Management.md#al48-sel-account-selection-reads-an-absent-5-hour-limit-account-limits-al52):
an account whose 5-hour limit is `absent` (a verified Ultra account) is ranked on its weekly
window, and the command prints `no 5h cap` for it instead of its superseded 5-hour share;
`--json` gives `fiveHour: null` and `fiveHourLimit: "absent"`, and `fiveHourLimit` for every
account. An account held at a limit whose reset is still ahead is listed among the excluded while
another account is free, as launch-time selection treats it.

### `ah accounts disable` and `ah accounts enable` (milestones OB9 to OB11)

```text
ah accounts disable <label> [--reason <state>] [--detail <text>] [--json]
ah accounts enable  <label> [--force] [--from-vault] [--dry-run] [--json]
```

Two verbs to take an account out of use with a recorded reason and to put it back. They are the
operator source of the **standing record** that
[Credentials-Management.md](Credentials-Management.md) `MAS-AREQ8` requires; this spec adds the
verbs, the record's storage and the restore path, and does **not** define the automatic sources
(the provider's usage body, a `403` fault, the second-channel check) or the selection exclusion,
which are `MAS-AREQ8`, `MAS-INV30` and milestone `MRP16` of the
[Model Access and Reserve Planning plan](../milestones/2026-11-15-Model-Access-And-Reserve-Planning.milestones.org).
`ah credentials disable` and `ah credentials enable` are the same two verbs (the lower-level
mechanism keeps its names for what it owns, as for `remove`); `ah credentials standing` is not
added. Gap found 2026-11-15: neither command group could do this, a vault mark carried no reason,
and `ah accounts list` showed an account the provider had suspended as `active`.

**The standing record.** One record per account, stored beside the registry entry and carried in
the account's vault object, so every device and the hub read the same record
(`MAS-INV29`: the hub keeps no standing that is not in its database):

| Field    | Meaning                                                                                                                              |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------ |
| `state`  | `active`, `suspended`, `payment_expired`, `disabled`, `credential_revoked` or `unknown` (the `MAS-AREQ8` set)                        |
| `detail` | A secret-free line of at most 500 characters, on one line, control characters refused; shown on every surface that shows the account |
| `since`  | When the state began (Unix ms, the device clock for the operator, the proxy's health clock for an automatic source)                  |
| `source` | `operator`, `usage_body`, `fault_403`, `second_channel` or `restore`                                                                 |
| `actor`  | For `operator`: the device name and the OS user (`<device>/<user>`); otherwise empty                                                 |

- **`disable`** sets the state to `--reason` (one of `suspended`, `payment_expired`, `disabled`,
  `credential_revoked`; default `disabled`; `active` and `unknown` are refused, they are not
  reasons) with `source = operator`. `--detail` is optional and is the place for the human reason
  ("card expired, owner renews by the 20th"). It stores no secret and refuses a value that looks
  like one. It never deletes a credential, never touches a credential object of the vault (the
  record is sealed into the account entry only, see "Where the record lives") and never logs a
  session out: a bound session keeps running (`MAS-INV3`), and only new bindings skip the account.
- **`enable`** sets the state to `active` with `source = operator`, `since` now, and clears the
  detail. It **refuses** while the latest automatic read (within one health window) still says
  `suspended`, `payment_expired`, `disabled` or `credential_revoked`, naming the source and its
  time; `--force` overrides and records `source = operator, detail = "forced over <state>"`, and
  the next automatic read may set the state again. Clearing is otherwise never done by anything
  but an `active` answer from the provider after `since`, or by this command. _Decided while
  implementing ASC3 (2026-11-16):_ the record holds only the latest read, so "the latest automatic
  read within one health window" is a record whose `source` is `usage_body`, `fault_403` or
  `second_channel`, whose state is one of the four that refuse (`suspended`, `payment_expired`,
  `disabled`, `credential_revoked`; an automatic `unknown` does not refuse, since the source could
  not say why; amended 2026-11-17, ASC4), and whose `since` is at most one hour old (a
  `since` ahead of the device clock counts as live). One hour is the proxy's default re-check
  interval of an account its provider refuses, so an older read has not been confirmed by the
  latest check (`ah_credentials::standing::LIVE_AUTOMATIC_READ_WINDOW`). An `enable` of an account
  that is already `active` is a no-op with or without `--force`, and leaves a `forced over …`
  detail in place until the state changes again.
- **Idempotent.** `disable` to the state already held, with the same detail, and `enable` of an
  active account, succeed with `"changed": false` and change nothing (no new `since`, no event).
  A `disable` of a different reason or detail replaces the record and keeps one history line.
  _Decided while implementing ASC3 (2026-11-16):_ the history line is the change's audit event
  (below); the record itself keeps no history. A change of the detail alone is an event whose
  `from` and `to` are the same state. A no-op contacts no hub and seals nothing.
- **Synchronised.** The record is a field of the account object, so `ah credentials sync`, `push`
  and `pull` carry it, and the hub stores it with the account. Writes are versioned; the later
  `since` wins, and on equal `since` the non-`active` state wins (the safe direction). A device
  that cannot reach the hub applies the change locally, prints that it is not yet shared and exits
  with the code below; it syncs on the next contact.
- **Where the record lives (OB9, decided while implementing ASC2, 2026-11-15).** In the registry it
  is the account entry's `[accounts.standing]` table; absent means `active` with no source, and
  the default record is never written, so a registry or vault object from before the record reads
  unchanged. In the vault it is `account.standing` of the account entry
  `acct_<name>_<agent>`, which any device may rewrite for the standing alone (as any device may
  retire an account), so a device that holds no secret of the account still publishes it. The hub
  is the account-limits sync server the device already names
  (`credentials.account-limits.sync-server`); it stores the record in its database table
  `account_standings` and exchanges records through `POST /api/v1/account-limits/standings`: the
  device sends every non-default record it holds and receives every record the hub stores. Sending
  every record on every contact (each `ah credentials sync` and each verb that changes a record)
  is what makes a change made while the hub was unreachable reach it at the next contact. A verb
  that changes a record also seals it into the account's entry of this device's vault at once when
  the vault opens without a prompt that has no terminal to answer it (`AH_VAULT_PASSPHRASE`, the OS
  keystore, or the prompt on a terminal, as `ah credentials retire` asks); the entry is uploaded by
  the next push or sync, as a retire's is. A locked vault, or an account with no entry yet, leaves
  the record in the registry, and the next unlocked publish seals it (decided while implementing
  ASC3, 2026-11-16). Every place that meets two
  copies (the registry reading the vault, a device sealing over the vault's copy, two concurrent
  vault versions, the hub's row) applies one merge: the later `since`, on an equal `since` the
  non-`active` state, and beyond that a fixed order over the remaining fields, so every copy
  converges whatever the order. A write's `since` is the device clock, raised to one millisecond
  after the record it replaces when that clock reads earlier, so a write always wins against the
  record it replaced. A device whose configuration names no hub has nothing to share and does not
  exit with `3`; its record still travels in the vault.
- **Shown.** `ah accounts list|show` and `ah credentials list|status` print the state and its
  reason (`payment_expired since Nov 14, by operator: card expired`), `--json` adds `standing`
  (`state`, `detail`, `since_ms`, `source`, `actor`). An account whose state is not `active` is never
  shown as available and has no "available in" time (`MAS-AREQ8` measure c). `ah credentials note`
  stays: it is a host-local free-text note and has no state; `standing.detail` is the shared,
  structured one. _Decided while implementing ASC3 (2026-11-16):_ the date is UTC, with the year
  when it is not the current one. Every `standing` object carries all five keys, `null` where the
  record has none (an account with no record reads `state: "active"`). In `ah accounts list|show`
  a non-active account's `status` is its standing state (text and `--json`, which also adds
  `standingLine`), so it never reads `active`. In `ah credentials list` the state line replaces the
  status word (the compact form shows the state alone); its `--json` keeps the registry's `status`
  beside `standing`. In `ah credentials status` the AVAILABLE cell, and the single view's
  `Available` line, read `no: <the line>`, the single view adds a `Standing` line for any record
  ever written, and `--json` gives such an account `availability`
  `{"state": "unavailable", "available_at_ms": null, "reason": "<state>", "stale": false}`.
- **Audit.** Every change appends one event `account.standing.changed` (`account`, `from`, `to`,
  `source`, `actor`, `at`, no detail text) to the event log; a no-op appends nothing. _Decided
  while implementing ASC3 (2026-11-16):_ the event log is `account-events.jsonl` in the credentials
  directory (mode `0600`), one JSON object per line with exactly the keys
  `event`, `account` (`<agent>:<name>`), `from`, `to`, `source`, `actor` and `at` (Unix ms, the
  writer's clock). The library's write (`set_standing`) appends it after the registry is written,
  so every source's change is logged, the automatic ones of `MRP16` included; a record merged in
  from the vault or the hub is another device's change and appends nothing here. An append that
  fails is reported as a warning and does not undo the change.
- **Exit codes.** `0` done or already so; `1` usage error or unknown account; `2` refused (a
  retired account, an `enable` over a live provider answer without `--force`, a missing vault
  object for `--from-vault`, and the other `--from-vault` refusals listed under "Restore from the
  vault", a locked vault among them); `3` applied on this device but not yet shared with the hub.
  _Decided while implementing ASC3 (2026-11-16):_ a `--reason` that is not one of the four reasons
  (`active`, `unknown` or any other word) and a refused `--detail` are usage errors (`1`); an
  argument the command-line parser itself rejects (a missing label, an unknown flag) exits `2`, as
  for every `ah` command. With `--json` the one object on stdout is
  `{"account", "action", "changed", "standing", "previous", "vault", "hub"}` (`vault`: `sealed`,
  `unchanged`, `locked`, `not_in_vault`, `no_vault` or `failed`; `hub`: `shared`,
  `not_yet_shared`, `no_hub` or `not_contacted` for a no-op), and for a failure
  `{"account", "changed": false, "error": {"code", "message"}}`; the message is also on stderr and
  never echoes a refused detail. The operator's `actor` is the device name a login enrolls
  (`AH_DEVICE_NAME`, else the host name) and the OS user (`USER`, `USERNAME` on Windows).

**Restore from the vault (`enable --from-vault`).** The case of 2026-11-15: an account whose sealed
account and credential objects are in this device's vault
(`credentials/vault/objects/acct_<name>_<agent>.json` and its `cred_*` objects) but which no
device registry lists, so `ah accounts list` does not show it and nothing can enable it.
`ah accounts enable <label> --from-vault` re-registers it without acquiring anything again:

- It needs the vault unlocked (the passphrase comes from the prompt or `AH_VAULT_PASSPHRASE`,
  never from a flag, as `ah credentials pull` does), reads the sealed objects, and writes the
  registry entry with the kind and provider the object states, `state = active`,
  `source = restore`, `since` now and `detail = "restored from vault"`. It prints no secret.
- It refuses (`2`) when the vault holds no object of that name (and names `ah credentials pull`,
  the bulk path that re-adds every synced account and shares this implementation), when the object
  is retired (a retired account comes back only through a new login), or when the identity read
  from the object's claims differs from an existing registry entry of the same name.
- `--dry-run` prints what it would register and changes nothing; with a locked vault it asks for
  the unlock and does not guess.
- It does not change the provider's view: if the provider still suspends the account, the next
  automatic read sets the standing again (that is the point of a recorded source).
- _Decided while implementing ASC4 (2026-11-17):_
  - **Order and exit codes.** The vault is unlocked first: from `AH_VAULT_PASSPHRASE` (or the
    other sources that unlock without asking: the passphrase file, the systemd credential, the
    enrolled OS keystore) or the prompt on a terminal. A vault that stays locked (no passphrase and
    no terminal), a wrong passphrase and a store with no vault are refused with `2` and change
    nothing, `--dry-run` included. Then, each a `2` that changes nothing: no account object of the
    name in this device's vault (the message names `ah credentials pull`); an object whose entry
    is retired, or whose account status is `retired`; an object whose entry is removed (an
    operator's removal, or a merge into another account, which the message names); an existing
    registry entry of the same name and agent whose identity differs. A name the vault holds under
    several agents is a usage error (`1`) asking for `<agent>:<name>`. The `<label>` names the
    vault's object as it names a registry entry for the other verbs: `<agent>:<name>`, a name or
    an alias the object records; an object of that name is matched before one with that alias.
  - **Identity.** The object's identity is the one its sealed credential's claims give, else the
    one its account entry records from claims; the entry's is its key file's claims, else the one
    its vault view records. Only two identities read from claims that differ refuse; a setup token
    or an API key carries none and never conflicts.
  - **Already listed.** An existing entry of the same name and agent whose identity does not
    conflict is not restored again: the command exits `0` with `changed: false` and writes
    nothing, so a repeated restore is a no-op (its standing is changed by `enable` without
    `--from-vault`).
  - **The registration is pull's.** The entry is written by the registration `ah credentials
pull` runs for one object (`vault_bridge::register_account_object`: a live envelope becomes a
    new entry with the object's name, agent, credential kind, aliases not taken here, at-rest
    encryption and credential, key file first) and then the registry's view of the vault for that
    account (`refresh_view_of`), so an account whose secret is on other devices is listed as a
    metadata entry, as a pull lists it. Only that account's entry is written (review, 2026-11-18):
    the whole view, which a pull recomputes, would also list every other account of the vault that
    has no secret here, so a restore of one account would change the listing of others. The standing is then written by the library's one write
    (`set_standing`, so the audit event fires), with an empty `actor` (the actor is the operator's
    only), sealed into the account's vault entry with the vault the restore unlocked, and shared
    with the hub; an unreachable hub exits `3` as for the other verbs.
  - **The credentials' lifecycle (review, 2026-11-18).** The restore honours what the vault
    records about the restored account's credentials, and touches no other account. A secret
    the vault records as a retired or removed credential is never written to a key file: neither
    when the account entry was re-derived by the retirement (`active, no credential`) nor when
    the account entry still carries that credential's secret (it and its credential entries
    disagree, as when the credential entry reaches the vault before the re-derived account
    entry, or an older version of the account entry is sealed again). The registration refuses
    such an envelope (`credential_not_active`, for `pull` as for the restore) and the registry's
    view lists the account without a secret, as
    [Vault-Account-Credentials-Operations.md § Retire and remove](Vault-Account-Credentials-Operations.md#retire-and-remove-at-both-levels-q89)
    lists an account with no active credential. A sealed copy of a rotating login is never
    materialized (Q60) and is listed `unclaimed`. In each case the restore still registers the
    account (exit `0`, its standing written): it is not refused, because an account without
    an active credential stays listed and the next credential is minted into it (Q85), and an
    inert rotating copy stays listed (Q78). It says so instead of only "metadata entry": the
    `restore` object gains `noCredential`, `null` when the credential was written, else
    `{"code", "message"}` with code `credential_not_active` (naming the credential and
    `ah credentials mint --provider <agent> --account <name>`),
    `single_holder_login_not_distributed` (naming `ah credentials add` on this device),
    `held_elsewhere` (naming the holders), `no_credential_recorded`, or `not_materialized` (the
    registration's own reason, when it wrote no credential where one was expected); the text
    report appends `no credential is restored on this device (<code>): <message>`, `--dry-run`
    included.
  - **Flags.** `--force` with `--from-vault` and `--dry-run` without it are usage errors (`1`).
  - **Output.** `--json` prints the verbs' object with `action: "restore"` and a `restore` object
    `{"object", "provider", "credentialKind", "entry" ("credential" or "metadata"),
"noCredential", "credentialObjects", "registered", "dryRun"}`. A `--dry-run` prints the standing it would write
    under `standing`, `previous: null`, `changed: false`, `vault: "unchanged"`,
    `hub: "not_contacted"`; in text, one line beginning `Would restore <agent>:<name>` and ending
    `nothing was changed (--dry-run)`.

**Verification** (hermetic, in `ah-cli` and `ah-credentials`, temp credentials root, a fake hub):
`ASC-T-1` disable records every field and `enable` clears them; `ASC-T-2` idempotence
(`changed: false`, no event); `ASC-T-3` a refused reason (`active`, `unknown`, a secret-looking
detail) changes nothing; `ASC-T-4` `enable` refuses over a live automatic `suspended` and `--force`
overrides with its own source; `ASC-T-5` the record round-trips through sync to a second device
and the hub, later `since` wins, equal `since` keeps the non-active state; `ASC-T-6` `list|show`
and `--json` show state and reason and never "available" for a non-active account; `ASC-T-7` the
audit event for a change and none for a no-op; `ASC-T-8` `--from-vault` re-registers an account
whose objects are sealed and unlisted (the `account-A` fixture shape), prints no secret, and
refuses a missing, a retired and an identity-mismatched object; `ASC-T-9` a locked vault is not
guessed; `ASC-T-10` `--from-vault` writes no secret of a credential the vault retired (the
account entry re-derived or still carrying it) and no sealed rotating copy, lists the account and
reports why (`noCredential`), refuses a removed and a merged object, a store with no vault, and
exits `3` with a hub it cannot reach. Falsifying mutations: `ASC-MUT-1` (disable deletes or rotates the credential), `ASC-MUT-2`
(the record is local only and not synced), `ASC-MUT-3` (`enable` ignores a live automatic state),
`ASC-MUT-4` (equal `since` lets `active` win), `ASC-MUT-5` (`--from-vault` writes the entry
without reading the sealed object, or accepts a retired one), `ASC-MUT-6` (the audit event stores
the detail text), `ASC-MUT-7` (the registration writes a secret the vault records as a retired
credential).

## Probe-then-seal

Before sealing, `add` probes the provider with the supplied credential, **at the endpoint that
provider's key is for**. A plan with a usage endpoint of its own is probed by **a one-shot run of its
Rank-2 collector** (`crates/ah-account-limits/src/api_collectors.rs`) rather than a second client, so
the endpoints, the auth headers and the parsers have one implementation.

A plan with no usage endpoint is probed by the **Anthropic-compatible key check**
(`crates/ah-account-limits/src/key_check.rs`): one minimal Messages request — `max_tokens` 1, a
one-character prompt, the plan's own model id — to the plan's own `ANTHROPIC_BASE_URL`. Like the
setup-token probe it spends a trace of model quota, so it is deliberately not a collector and the
limits scheduler can never run it.

A key is **never** probed against another product of the same vendor.

| Provider        | Probe                                                                                | Status                                                                          |
| --------------- | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------- |
| `kimi`          | `POST https://api.kimi.ai/coding/v1/messages`, model `kimi-for-coding` (key check)   | UNVERIFIED on the wire: base, model and header from Moonshot's Claude Code docs |
| `kimi-platform` | `GET https://api.moonshot.ai/v1/users/me/balance` (collector `moonshot.balance`)     | existing collector                                                              |
| Z.ai            | `zai.quota_limit`                                                                    | existing collector                                                              |
| MiniMax         | `GET …/coding_plan/remains` with the key and `GroupId` (collector `minimax.remains`) | UNVERIFIED: shape from MiniMax docs, no live payload                            |
| Cursor key      | the Cursor collector                                                                 | existing collector                                                              |

The key check reads the status alone, and only a refusal of the credential stops the import:

| Status             | Verdict                                                                                                                   |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------- |
| 2xx, 429           | accepted (a 429 means the gateway recognised the key well enough to meter it)                                             |
| 400, 422           | accepted — validation happens after authentication, so a model id this tier does not serve must not throw a good key away |
| 401, 403           | **refused**; nothing is sealed                                                                                            |
| 404, 405           | no Messages API at this base URL: inconclusive, nothing is sealed                                                         |
| 5xx, anything else | inconclusive, nothing is sealed                                                                                           |

The Kimi keys are presented as `x-api-key`, the header their own documentation gives
(`ANTHROPIC_API_KEY`); the plans with a usage endpoint present `Authorization: Bearer`, as their
collectors do.

The outcome decides what happens:

| Probe outcome                          | Seal?                               | User sees                                                                     |
| -------------------------------------- | ----------------------------------- | ----------------------------------------------------------------------------- |
| 2xx and parsed                         | yes, `verified`                     | plan and limits                                                               |
| 2xx, body does not parse (shape drift) | yes, `verified`                     | "key accepted; limits unknown until Agent Harbor is updated"                  |
| 401 or 403                             | **no**                              | "the provider refused this key", the method's `helpUrl`, and the re-mint step |
| missing required companion             | **no** (refused before any request) | the missing field and its `helpUrl`                                           |
| network failure, timeout, 5xx          | **no**                              | the error, and `--no-probe` as the offline escape hatch                       |
| provider has no probe                  | yes, `unverified`                   | "no usage endpoint; the key is checked on first use"                          |
| `--no-probe`                           | yes, `unverified`                   | the same; the first use or limits sweep verifies it                           |

A refused key is never sealed. The raw probe response is logged only after the redaction pass of
[Subscription-Model.md](Subscription-Model.md) §Security.

## Initial policy (`--only`)

`ah accounts add <provider> --only <classification[,…]> --scope <layer>` writes the account's
allowed-classifications policy ([Fleet-Account-Repo-Policy.md](Fleet-Account-Repo-Policy.md), R1)
through the same writer as `ah policy account <label> --only … --scope …`. `--scope` is required
whenever `--only` is given, with no default, as for `ah policy`.

The policy is written **before** the credential is sealed. An account therefore never exists without
its restriction, not even for a moment. If the seal then fails, the policy stays behind, naming an
account that does not exist, which admits nothing. A retry of the same command is idempotent.

## REST: key submission

`POST /api/v1/accounts` takes `{ provider, method, label, fields }`, runs the same probe, and seals.
It returns the `--json` object above. It mirrors `CreateLoginRequest` for the paste-shaped methods,
which today have no endpoint. A secret field is accepted only in the request body. It is never echoed
in the response, an error or a log line. The handler and the CLI call one library function, so the
probe-then-seal table above has one implementation.

For the `setup_token` method the request carries the token in the `token` field
(`{ provider: "claude", method: "setup_token", fields: { token } }`), and the endpoint stores it as a
shared `LongLivedIssuedToken` (`ah_credentials::onboarding::onboard_setup_token`), unverified, with
the same `CreateAccountResponse` shape (`method: "setup_token"`, `credentialKind:
"long-lived-issued-token"`, `accountId: "claude:<label>"`; 201 when stored, 200 when the same token
is already there, 409 for a label holding another token without `replace`, 422 for a value that is
not shaped like a setup token). **The endpoint never starts `claude setup-token`**
([Hard-Credential-Enrollment-and-Transfer.md](Hard-Credential-Enrollment-and-Transfer.md) §1.5.2:
a page shows the command and does not start ceremonies). A `setup_token` request without a token
answers **400** with a message of its own: the method mints a token with the provider's own CLI on
the operator's machine, which this endpoint never starts; run `ah accounts add claude --method
setup-token` there, or send a token already minted. That message is distinct from the "do not drive
yet" 400 that `cli_login` and `browser_session` still answer.

## WebUI

`webui/app/src/pages/credentials/` (the page View and ViewModel behind
`routes/portal/credentials.tsx`) and `CredentialsManager.tsx`:

- The provider picker is driven by a providers listing, not the hard-coded
  chatgpt/claude/gemini/cursor/grok list, so Kimi, Z.ai and MiniMax appear.
- An `api_key` method renders a password input per secret field, plain inputs for companions, a
  "where to get your key" link (`helpUrl`), and the probe result inline. The secret is held in the
  input only. It is posted once and never bound to a rendered value.
- Providers whose preferred method is a login keep the existing sign-in and enroll path.

## Security

- No secret on argv, in a response, in a log line, or in a rendered value (the never-render-secret
  invariant of `CredentialsManager.tsx`).
- The probe sends the key only to the provider's own API host, which is fixed by the collector and
  never taken from the descriptor or from user input.
- `--only` narrows; it never widens. It is the policy writer's sugar and carries that spec's
  invariants.

## Milestones

| ID   | Deliverable                                                                                                                                                                                                   | Verification (hermetic)                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ---- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- |
| OB0  | This spec                                                                                                                                                                                                     | Spec committed                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| OB1  | `onboardingMethods` on the contract; the matrix gains `kimi`, `zai`, `minimax` from the coding-plan recipes                                                                                                   | Contract serde round-trip; absent field reads as empty; custody always equals `CredentialKind::scope()`; exactly one `preferred` per provider; MiniMax requires `group_id`                                                                                                                                                                                                                                                                                                              |
| OB2  | MiniMax across the provider seams (`LimitProvider`, collector, `account_ref`); see Account-Limits-Dashboard.md milestone AL29                                                                                 | That milestone's tests                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| OB3  | `ah accounts add/list/show/remove` with probe-then-seal, `--json`, `--no-probe`, idempotence                                                                                                                  | CLI tests on a temp credentials root against a loopback provider: MiniMax key + group seals; a dud key is refused (401) and not sealed; a missing group is refused before any request; the `--json` output round-trips and contains no secret                                                                                                                                                                                                                                           |
| OB4  | `--only` (after Fleet-Account-Repo-Policy FP1 and FP3)                                                                                                                                                        | `add minimax --only open-source --scope org` writes the policy, then seals; `--only` without `--scope` is refused                                                                                                                                                                                                                                                                                                                                                                       |
| OB5  | `POST /api/v1/accounts`                                                                                                                                                                                       | Contract and handler tests; the response and errors never contain the key                                                                                                                                                                                                                                                                                                                                                                                                               |
| OB6  | WebUI api-key control, de-hardcoded provider list                                                                                                                                                             | Component and view-model tests; a secret is never rendered back                                                                                                                                                                                                                                                                                                                                                                                                                         |
| OB7  | Moonshot's two Kimi products as two providers, with the Anthropic-compatible key check                                                                                                                        | Recipe tests (the two products share no origin or console; every recipe can check a key); key-check verdict and request-shape tests; onboarding tests on a loopback provider: a membership key is checked on its own Messages API and never reaches the platform's balance endpoint, a 401 there names the Kimi Code console, a 400 still proves the key, a platform key still reads the balance; the descriptor's two providers point at their own consoles                            |
| OB8  | `ah accounts add claude --method setup-token` mints through the `mint.rs` seam; `POST /api/v1/accounts` stores a pasted setup token and never spawns the ceremony; `ah credentials reauth` preserves the kind | `ah-cli` tests with a fake `claude` binary: the mint stores a shared `LongLivedIssuedToken` (registry kind equals the payload's classification), an occupied label is refused before a mint, a failed/cancelled/token-less mint stores nothing, reauth re-mints a setup token and needs `--allow-kind-change` (with a warning) for a regular login, no token in any output; REST: the status table, a pasted token round-trip, and a fake `claude` on `PATH` that records no invocation |
| OB9  | The standing record (`state`, `detail`, `since`, `source`, `actor`) beside the registry entry and in the vault account object, versioned and carried by sync, push, pull and the hub (`MAS-INV29`)            | `ASC-T-5`, `ASC-MUT-2`, `ASC-MUT-4`: the record round-trips to a second device and the hub; a local-only record turns the test red                                                                                                                                                                                                                                                                                                                                                      |
| OB10 | `ah accounts disable` and `enable` (and the same verbs on `ah credentials`), `list                                                                                                                            | show`and`--json` standing, the audit event, exit codes                                                                                                                                                                                                                                                                                                                                                                                                                                  | `ASC-T-1`..`ASC-T-4`, `ASC-T-6`, `ASC-T-7`, `ASC-MUT-1`, `ASC-MUT-3`, `ASC-MUT-6` |
| OB11 | `enable --from-vault`: re-register an account whose sealed objects are in the vault and in no registry; shares its implementation with `ah credentials pull`                                                  | `ASC-T-8`, `ASC-T-9`, `ASC-MUT-5`: the `account-A` fixture shape is re-registered and no secret is printed                                                                                                                                                                                                                                                                                                                                                                              |

### Status

- **OB1** implemented (2026-10-29): the contract, the catalog (`handlers/login/onboarding.rs`), and
  the shared choice rule `LoginCapabilitiesResponse::onboarding_method`.
- **OB3** implemented (2026-10-29) for the `api_key` methods of Kimi, Z.ai and MiniMax. The library
  is `ah_credentials::onboarding` (`onboard_key`, `KeyProbe`/`CollectorProbe`); its tests run
  against the loopback provider (MiniMax key and group sealed where the collector reads them, a
  refused key not sealed, a missing group refused before any request, idempotence and `--replace`,
  unreachable versus `--no-probe`, drift sealed with unknown limits, no key in any output; the
  refused-key test fails under a mutation that seals on 401). `ah accounts add|list|show|remove`
  is the thin CLI over it. Its CLI-level tests (2026-11-20,
  `crates/ah-cli/tests/accounts_onboarding_cli.rs`) run the real `ah` binary against the loopback
  MiniMax: a key on stdin and its group are checked once and sealed, `--json` is one object with no
  key, re-adding is unchanged with no second check, `list`/`show` (by label and by
  `<agent>:<label>`) name the account and `remove` takes it out; a 401 exits non-zero naming the
  console and seals nothing; a missing group is refused before any request. Login-shaped methods (`cli_login`,
  `browser_session`) point to `ah credentials add` / `import` until `ah accounts add` drives
  them (`setup_token` is driven since OB8, below). `--only` is OB4.
- **OB5** implemented (2026-10-31): `POST /api/v1/accounts` (`CreateAccountRequest` /
  `CreateAccountResponse`, OpenAPI and the TS client's `createAccount` updated), mounted with the
  credentials routes' tenant middleware and owner scoping. The descriptor-to-submission rule is one
  function, `ah_rest_server::handlers::login::key_submission`, shared with `ah accounts add`. The
  daemon's `RegistryCredentialsProvider` gains its one write, `add_key_account`, over the same
  `onboard_key`; any other provider refuses. Refusals answer 400 (missing or undeclared field),
  409 (label taken), 422 (key refused), 503 (provider unreachable) and 403 (another
  organization); a storage failure answers 500 without its detail. The request's `Debug` prints
  field names only. Tests: the provider path against the loopback provider (stored, then listed
  without the key; a refused key and a foreign owner store nothing) and the status mapping.
- **OB4** implemented (2026-10-31): `ah accounts add <provider> --only <class,…> --scope <S>`.
  `--only` and `--scope` require each other, so there is no default scope. The policy is written
  through `config_core::account_policy_store` (Fleet-Account-Repo-Policy FP3) for the account
  token `opencode:<label>`. It is written by `ah_credentials::onboarding::onboard_key_with`'s
  pre-seal step: after the provider accepted the key and before the seal, so a refused key leaves
  no policy, and a failed policy write stores no key. The step also runs for an unchanged key, so
  re-running adds a policy. As for `ah policy`, only `--scope user` is writable until FP4; the
  database scopes are refused before anything is probed. `--json` adds a `policy` object. Tests:
  the step runs between probe and seal (it sees no sealed key), never for a refused key, again for
  an unchanged one, and a failing step stores nothing. The CLI-level tests (2026-11-20, as for
  OB3) run the flag rules: `--only` without `--scope` and `--scope` without `--only` are usage
  errors, `--scope org` is refused before the provider is called, and `--only open-source --scope
user` writes the policy for `opencode:<label>` into the user layer, seals the key and reports the
  policy in `--json`; re-running it changes neither.
- **OB6** implemented (2026-10-31). The Add-account picker is the server's provider listing:
  `GET /api/v1/login-capabilities`, `LoginProvidersResponse`, built from `CATALOG_PROVIDERS` and
  the same descriptors, with the TS client's `getLoginProviders`. An older server without the
  listing gets the five built-in sign-in providers. A provider whose preferred method is `api_key`
  gets `ApiKeyOnboardingForm`, whose inputs are the method's declared fields. The secret is a
  password input; the form shows the "where do I get my key" link, checks required fields inline,
  posts through `createAccount`, and shows the verdict or the refusal. Its inputs are uncontrolled
  and reset after every submit, so no key is bound back into the page. A method kind this version
  does not know renders "not supported here" with the `ah accounts add` command. Login-shaped
  methods keep the existing sign-in flow. Tests: the view model (listing and fallback, form from
  fields, defensive kinds, request shape, outcome text) and the component (submit once, verdict,
  key cleared and absent from the DOM, missing field refused before sending, refusal shown).
- **OB7** implemented (2026-10-29): Moonshot's two products are two providers, `kimi` (the Kimi
  Code membership) and `kimi-platform` (the pay-as-you-go Kimi API Platform, aliases `moonshot` and
  `moonshotai`), each with its own recipe, console URL, Anthropic-compatible base and probe. The
  membership is checked by the new Anthropic-compatible key check against
  `api.kimi.ai/coding/v1/messages`; the platform keeps `moonshot.balance`. The membership's key is
  sealed under the OpenCode member `kimi-code`, read as its own credential family, so the platform's
  balance collector can never be run against a membership key and report a healthy account as
  signed out. A coding-plan member is never presented through
  `provider_headers`: it is Anthropic-_compatible_, not Anthropic, and a guard test holds that.
- **NEEDS-LIVE (operator workstation).** The membership probe is unverified on the wire: the base
  URL `https://api.kimi.ai/coding`, the model id `kimi-for-coding` and the `x-api-key` header all
  come from Moonshot's own Claude Code integration docs, not from a recorded response. If the
  gateway wants `Authorization: Bearer` (the `ANTHROPIC_AUTH_TOKEN` shape) instead, the check will
  read 401 and refuse a valid key; `--no-probe` is the workaround, and the fix is one line in
  `KeyPlan::key_header`. The MiniMax probe inherits AL29's open questions (origin, `GroupId`, how a
  refused key answers).
- **AL32** (Account-Limits-Dashboard.md) made the membership a first-class limit provider,
  `kimi-code`, with the `kimi_code.key_check` collector against `api.kimi.ai/coding`: a quota probe,
  run only within `[credentials.account-limits.probe]`'s bounds, whose answer's own rate-limit
  headers are the only usage the plan states. A membership account therefore names Kimi Code on the
  dashboard instead of falling into "other providers", and the platform's balance collector can
  never be handed its key.
- **OB8** implemented (2026-10-30; `issues/2026-10-30-ah-cannot-mint-or-refresh-a-claude-setup-token-and-credentials-reauth-replaces-a-setup-token-with-a-regular-login.org`).
  The OB3 note above that login-shaped methods point to `ah credentials add` / `import` now holds
  only for `cli_login` and `browser_session`: `ah accounts add claude --method setup-token` mints (or
  stores a pasted token), as described under "CLI: `ah accounts`". REST stores a pasted token and
  refuses to mint (section 1.5.2). `ah credentials reauth` chooses its acquirer by the stored kind
  ([Credentials-Management.md](Credentials-Management.md), `ah credentials reauth`). The reauth
  work also fixed a defect found on the way: reauth of any existing account stored its new login
  through the add path and failed with "Account already exists".
- **Later milestone.** Presenting either Kimi key through the proxy at agent launch needs a provider
  of its own in the proxy's injection rules and in RAR's `allowed-providers` vocabulary, both owned
  by the credential-acquisition campaign; it is recorded here as a proposal to that campaign.

## Verification

The provider endpoint is the only mock: a loopback HTTP server stands in for it, because provider
responses are not ours, are rate-limited and change without notice. Real parsers, real storage on a
temp root, and the real CLI binary are used everywhere else. Live probes run only on the operator
workstation.
