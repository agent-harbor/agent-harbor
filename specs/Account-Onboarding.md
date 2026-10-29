---
title: Account Onboarding — One Capability Descriptor, CLI and WebUI Renderers
status: Draft
last_updated: 2026-10-29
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

| Key       | Aliases                          | Methods (preferred first)        |
| --------- | -------------------------------- | -------------------------------- |
| `claude`  | `anthropic`                      | `setup_token`, `browser_session` |
| `chatgpt` | `openai`, `codex`                | `cli_login`, `browser_session`   |
| `gemini`  | `google`                         | `cli_login`, `browser_session`   |
| `cursor`  |                                  | `api_key`, `browser_session`     |
| `grok`    | `xai`                            | `browser_session`                |
| `kimi`    | `moonshot`, `moonshotai`         | `api_key`                        |
| `zai`     | `glm`, `z.ai`, `zai-coding-plan` | `api_key`                        |
| `minimax` |                                  | `api_key` (key + `group_id`)     |

Kimi, Z.ai and MiniMax are **providers, not agents**. They are not added to `AgentSoftware`, which
enumerates coding-agent binaries. Their keys are sealed as an **OpenCode** account payload keyed by
models.dev provider id (`moonshotai`, `zai-coding-plan`, `minimax`), the shape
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

Non-key methods (`setup_token`, `cli_login`, `browser_session`) dispatch to the existing
`ah credentials` acquisition flows. `ah accounts` adds no second implementation of them.

## Probe-then-seal

Before sealing, `add` probes the provider with the supplied credential. The probe is **a one-shot run
of the provider's Rank-2 collector** (`crates/ah-account-limits/src/api_collectors.rs`) rather than a
second client, so the endpoints, the auth headers and the parsers have one implementation.

| Provider   | Probe                                                                                | Status                                               |
| ---------- | ------------------------------------------------------------------------------------ | ---------------------------------------------------- |
| Kimi       | `GET https://api.moonshot.ai/v1/users/me/balance` (collector `moonshot.balance`)     | existing collector                                   |
| Z.ai       | `zai.quota_limit`                                                                    | existing collector                                   |
| MiniMax    | `GET …/coding_plan/remains` with the key and `GroupId` (collector `minimax.remains`) | UNVERIFIED: shape from MiniMax docs, no live payload |
| Cursor key | the Cursor collector                                                                 | existing collector                                   |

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

| ID  | Deliverable                                                                                                                   | Verification (hermetic)                                                                                                                                                                                                                       |
| --- | ----------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| OB0 | This spec                                                                                                                     | Spec committed                                                                                                                                                                                                                                |
| OB1 | `onboardingMethods` on the contract; the matrix gains `kimi`, `zai`, `minimax` from the coding-plan recipes                   | Contract serde round-trip; absent field reads as empty; custody always equals `CredentialKind::scope()`; exactly one `preferred` per provider; MiniMax requires `group_id`                                                                    |
| OB2 | MiniMax across the provider seams (`LimitProvider`, collector, `account_ref`); see Account-Limits-Dashboard.md milestone AL29 | That milestone's tests                                                                                                                                                                                                                        |
| OB3 | `ah accounts add/list/show/remove` with probe-then-seal, `--json`, `--no-probe`, idempotence                                  | CLI tests on a temp credentials root against a loopback provider: MiniMax key + group seals; a dud key is refused (401) and not sealed; a missing group is refused before any request; the `--json` output round-trips and contains no secret |
| OB4 | `--only` (after Fleet-Account-Repo-Policy FP1 and FP3)                                                                        | `add minimax --only open-source --scope org` writes the policy, then seals; `--only` without `--scope` is refused                                                                                                                             |
| OB5 | `POST /api/v1/accounts`                                                                                                       | Contract and handler tests; the response and errors never contain the key                                                                                                                                                                     |
| OB6 | WebUI api-key control, de-hardcoded provider list                                                                             | Component and view-model tests; a secret is never rendered back                                                                                                                                                                               |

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
  does not fit this host's disk). Login-shaped methods (`setup_token`, `cli_login`,
  `browser_session`) point to `ah credentials add` / `import` until `ah accounts add` drives
  them. `--only` is OB4.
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
- **NEEDS-LIVE (operator workstation).** Whether a Kimi Code key is accepted by the Kimi
  platform's balance endpoint (`api.moonshot.ai`) is unconfirmed: if the coding-plan key is
  served only by the coding endpoint, the probe would refuse a valid key, and `--no-probe` is the
  workaround until the probe targets the right endpoint. The MiniMax probe inherits AL29's open
  questions (origin, `GroupId`, how a refused key answers).

## Verification

The provider endpoint is the only mock: a loopback HTTP server stands in for it, because provider
responses are not ours, are rate-limited and change without notice. Real parsers, real storage on a
temp root, and the real CLI binary are used everywhere else. Live probes run only on the operator
workstation.
