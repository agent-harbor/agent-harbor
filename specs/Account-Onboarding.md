---
title: Account Onboarding — One Capability Descriptor, CLI and WebUI Renderers
status: Draft
last_updated: 2026-10-30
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

| Overlap                 | Today                                                                                                                        | This spec proposes                                                                                                    |
| ----------------------- | ---------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| Add-account entry point | `ah credentials` verbs per acquisition mechanism                                                                             | `ah accounts add <provider>` dispatches to them from the descriptor; `ah credentials` stays the lower-level mechanism |
| Key-shaped onboarding   | per-agent one-offs: Amp no-echo prompt (`crates/ah-cli/src/credentials/amp.rs`), env-only keys for cursor/goose/qwen/copilot | one descriptor-driven `api_key` path; the one-offs stay until they are migrated onto it                               |
| Provider catalog        | fanned out over `AgentSoftware`, `ProviderKind`, `LimitProvider`, `canonical_provider`                                       | unchanged in this spec; the fan-out is recorded as a defect (see "Provider catalog")                                  |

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

`webui/app/src/routes/portal/credentials.tsx` and `CredentialsManager.tsx`:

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

| ID  | Deliverable                                                                                                                                                                                                   | Verification (hermetic)                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| OB0 | This spec                                                                                                                                                                                                     | Spec committed                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| OB1 | `onboardingMethods` on the contract; the matrix gains `kimi`, `zai`, `minimax` from the coding-plan recipes                                                                                                   | Contract serde round-trip; absent field reads as empty; custody always equals `CredentialKind::scope()`; exactly one `preferred` per provider; MiniMax requires `group_id`                                                                                                                                                                                                                                                                                                              |
| OB2 | MiniMax across the provider seams (`LimitProvider`, collector, `account_ref`); see Account-Limits-Dashboard.md milestone AL29                                                                                 | That milestone's tests                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| OB3 | `ah accounts add/list/show/remove` with probe-then-seal, `--json`, `--no-probe`, idempotence                                                                                                                  | CLI tests on a temp credentials root against a loopback provider: MiniMax key + group seals; a dud key is refused (401) and not sealed; a missing group is refused before any request; the `--json` output round-trips and contains no secret                                                                                                                                                                                                                                           |
| OB4 | `--only` (after Fleet-Account-Repo-Policy FP1 and FP3)                                                                                                                                                        | `add minimax --only open-source --scope org` writes the policy, then seals; `--only` without `--scope` is refused                                                                                                                                                                                                                                                                                                                                                                       |
| OB5 | `POST /api/v1/accounts`                                                                                                                                                                                       | Contract and handler tests; the response and errors never contain the key                                                                                                                                                                                                                                                                                                                                                                                                               |
| OB6 | WebUI api-key control, de-hardcoded provider list                                                                                                                                                             | Component and view-model tests; a secret is never rendered back                                                                                                                                                                                                                                                                                                                                                                                                                         |
| OB7 | Moonshot's two Kimi products as two providers, with the Anthropic-compatible key check                                                                                                                        | Recipe tests (the two products share no origin or console; every recipe can check a key); key-check verdict and request-shape tests; onboarding tests on a loopback provider: a membership key is checked on its own Messages API and never reaches the platform's balance endpoint, a 401 there names the Kimi Code console, a 400 still proves the key, a platform key still reads the balance; the descriptor's two providers point at their own consoles                            |
| OB8 | `ah accounts add claude --method setup-token` mints through the `mint.rs` seam; `POST /api/v1/accounts` stores a pasted setup token and never spawns the ceremony; `ah credentials reauth` preserves the kind | `ah-cli` tests with a fake `claude` binary: the mint stores a shared `LongLivedIssuedToken` (registry kind equals the payload's classification), an occupied label is refused before a mint, a failed/cancelled/token-less mint stores nothing, reauth re-mints a setup token and needs `--allow-kind-change` (with a warning) for a regular login, no token in any output; REST: the status table, a pasted token round-trip, and a fake `claude` on `PATH` that records no invocation |

### Status

- **OB1** implemented (2026-10-29): the contract, the catalog (`handlers/login/onboarding.rs`), and
  the shared choice rule `LoginCapabilitiesResponse::onboarding_method`.
- **OB3** implemented (2026-10-29) for the `api_key` methods of Kimi, Z.ai and MiniMax. The library
  is `ah_credentials::onboarding` (`onboard_key`, `KeyProbe`/`CollectorProbe`); its tests run
  against the loopback provider (MiniMax key and group sealed where the collector reads them, a
  refused key not sealed, a missing group refused before any request, idempotence and `--replace`,
  unreachable versus `--no-probe`, drift sealed with unknown limits, no key in any output; the
  refused-key test fails under a mutation that seals on 401). `ah accounts add|list|show|remove`
  is the thin CLI over it, type-checked; no CLI-level test has run yet (an `ah-cli` test build
  does not fit this host's disk). Login-shaped methods (`cli_login`,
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
  an unchanged one, and a failing step stores nothing. The clap flag rules are type-checked but
  not yet executed by a CLI-level test.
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
