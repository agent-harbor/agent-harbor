---
title: Pre-Built Department SaaS Connectors and Extension Presets
status: Draft
last_updated: 2026-11-05
---

# Pre-Built Department SaaS Connectors and Extension Presets

<!-- cspell:words docusign pandadoc quickbooks xero hubspot brex intuit soql webflow bluesky ga4 redline redlines battlecards unreviewed exfiltrated iban msas payables BANKTRANSACTION itin firstname lastname -->

> **Status:** ☐ Proposed. Composes [Extensions](Extensions.md),
> [Workspace Templates](Workspace-Templates.md),
> [Organizational Context](Organizational-Context.md),
> [Credentials Management](Credentials-Management.md),
> [Outbound Secret Shielding](Outbound-Secret-Shielding.md), and
> [Trigger Bindings](Trigger-Bindings.md).
> Tracked in [2026-10-22-Department-SaaS-Connectors.milestones.org](../milestones/2026-10-22-Department-SaaS-Connectors.milestones.org).

## Summary

For one human to own an entire non-engineering department — **Finance &
Billing**, **Marketing, Growth & CRM**, or **Legal, Ops & Knowledge** — agents
must connect to the external systems of record where revenue, bank ledgers,
customer pipelines, search analytics, and legal contracts live. Connecting an AI
agent directly to production SaaS APIs with raw read-write credentials, however,
creates two unacceptable risks:

1. **Unapproved External Mutations:** A hallucinating or prompt-injected agent
   could issue a Stripe refund, post an unbalanced QuickBooks journal entry,
   publish an unreviewed social post, or send a binding DocuSign MSA without
   human sign-off.
2. **Credential & PII Exfiltration:** Raw OAuth tokens, bank account numbers,
   customer PII, or confidential contract terms could leak into third-party LLM
   provider logs or be exfiltrated by adversarial inbound content.

This specification defines **Pre-Built Department SaaS Connectors**: turnkey
[Extensions](Extensions.md) (`categories = ["saas-connector", "department-preset"]`)
shipped in `ah-lib/extensions/` and activated via `--with <connector>`. Each
connector bundles:

- an MCP server (`[[mcp_servers]]`) and domain skills (`[[skills]]`) integrated
  with [Accounting-Operations](../ah-lib/skills/Accounting-Operations.md) and
  [Marketing-Operations](../ah-lib/skills/Marketing-Operations.md);
- vault-backed OAuth2 / API credential acquisition (`ah credentials add --service
<service>`);
- destination-locked egress brokering and reversible PII/secret tokenization
  ([Outbound Secret Shielding](Outbound-Secret-Shielding.md));
- a structural **Read-Only Default vs. Write-Gated Consent Boundary** enforced by
  the Tool Gateway and routed through `[org.escalation]` (`spend.approve`,
  `publication.approve`, `legal.approve`); and
- authenticated webhook and polling [Trigger Bindings](Trigger-Bindings.md) that
  wake department workflows on external SaaS events.

## Goals [status:proposed]

- Ship 11 turnkey non-engineering SaaS connectors in `ah-lib/extensions/` across
  **Finance & Billing**, **Marketing, Growth & CRM**, and **Legal, Ops &
  Knowledge**, plus department preset bundles (`--with finance-suite`,
  `--with marketing-suite`, `--with legal-suite`).
- Support ergonomic `--with <connector>` selection on `ah agent start`,
  `ah claude`, `ah codex`, `ah task create`, and
  `ah workspace init --template <name> --with <connector>`.
- Seal all SaaS API keys, bearer tokens, and OAuth2 refresh tokens inside the
  encrypted vault (`crates/ah-vault`), refreshing short-lived access tokens
  out-of-process in `crates/ah-credential-broker` so agent sandboxes never hold
  long-lived credentials in cleartext.
- Enforce a structural **Read-Only vs. Write-Gated Tool Policy** (`[connector_policy]`):
  read/ingest tools execute immediately to populate workspace artifacts, whereas
  any mutating or outward-facing tool call is intercepted and converted into a
  durable **Approval Proposal** gated by `OrgContext::escalation_chain`.
- Protect financial identifiers (IBANs, routing numbers, taxpayer ids, live
  Stripe keys), customer CRM contact PII and counterparty signatories with the
  built-in [Outbound Secret Shielding](Outbound-Secret-Shielding.md) patterns,
  and every connector credential with destination-locked TLS egress rules. The
  patterns' coverage boundaries (for example non-IBAN account numbers and
  contract dollar figures are not covered) are stated in
  [Outbound Secret Shielding for Department Data](#outbound-secret-shielding-for-department-data).
- Provide pre-built HMAC-verified webhook and cursor-polled trigger adapters
  ([Trigger Bindings](Trigger-Bindings.md)) for Stripe, QuickBooks, Xero,
  HubSpot, Salesforce, Google Search Console, and DocuSign/PandaDoc.

## Non-Goals

- Replacing the workspace's versioned textual artifacts with SaaS state. External
  SaaS tools are **sources of truth for external events and execution targets for
  approved actions**, while analysis, ledgers, battlecards, and redlines are
  always materialized as durable text files under `departments/<dept>/` and
  `specs/`.
- Granting agents direct payment-initiation or wire-transfer authority on bank
  treasury connectors (`mercury-brex-treasury` is strictly read-only at the
  protocol floor).

## Architecture

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│ Agent Session (Sandboxed Worker or Scheduled Department Run)                 │
│   Launched with: ah claude --with stripe-finance --with docusign-pandadoc    │
└───────────────┬──────────────────────────────────────────────┬───────────────┘
                │ 1. LLM Traffic                               │ 2. MCP Tool Call
                ▼                                              ▼
┌───────────────────────────────────────────┐  ┌───────────────────────────────┐
│ Active Proxy & Outbound Secret Shielding  │  │ Connector Tool Gateway        │
│ • Tokenizes bank acct #, EIN/SSN, PII,    │  │ • Inspects [connector_policy] │
│   and contract dollar figures before LLM  │  │ • Read tool? ──► Execute      │
│ • Rehydrates only in trusted sessions     │  │ • Write tool? ──► Intercept & │
└───────────────────────────────────────────┘  │   emit Approval Proposal      │
                                               └───────┬───────────────┬───────┘
                                                       │ Read          │ Write Proposal
                                                       │ (Allowed)     ▼
                                                       │      ┌────────────────────────┐
                                                       │      │ OrgContext Escalation  │
                                                       │      │ • spend.approve        │
                                                       │      │ • publication.approve  │
                                                       │      │ • legal.approve        │
                                                       │      └────────┬───────────────┘
                                                       │               │ Approved!
                                                       ▼               ▼
                                               ┌───────────────────────────────┐
                                               │ Out-of-Process Egress Broker  │
                                               │ (crates/ah-credential-broker) │
                                               │ • Unseals DEK from ah-vault   │
                                               │ • Refreshes OAuth2 token      │
                                               │ • Enforces destination host   │
                                               │   allowlist (api.stripe.com)  │
                                               └───────────────┬───────────────┘
                                                               │ HTTPS
                                                               ▼
                                               ┌───────────────────────────────┐
                                               │ External SaaS API / Webhooks  │
                                               └───────────────────────────────┘
```

### Extension Manifest Schema (`[connector_policy]` & `[[trigger_adapters]]`)

Each SaaS connector is a standard Extension in `ah-lib/extensions/<name>/extension.toml`
declaring `categories = ["saas-connector"]` (or `["department-preset"]` for
multi-connector bundles). `crates/ah-extensions/src/schema.rs` extends
`ExtraManifest` with `[connector_policy]` and `[[trigger_adapters]]`:

```toml
name = "stripe-finance"
version = "1.0.0"
title = "Stripe Finance & Billing Connector"
description = "Read-only Stripe ledger, subscriptions, MRR/churn telemetry, and write-gated refund/credit-note proposals."
readme = "README.md"
categories = ["saas-connector"]

[[skills]]
path = "skills/stripe-reconciliation.md"

[[mcp_servers]]
name = "stripe"
type = "stdio"
command = "ah-mcp-connector"
args = ["stripe", "--mode", "${options.access_mode}"]

[[credentials]]
name = "stripe-restricted-key"
kind = "api_key"
scopes = ["charges:read", "invoices:read", "subscriptions:read", "balance_transactions:read"]
inject_as = { env = "STRIPE_API_KEY" }

[[options]]
key = "access_mode"
type = "enum"
enum = ["read-only", "write-gated"]
default = "write-gated"
label = "Connector access policy mode"

[[options]]
key = "artifact_inbox_dir"
type = "string"
default = "departments/finance/inbox/stripe"
label = "Workspace directory for ingested Stripe statements and dispute artifacts"

[connector_policy]
department = "finance"
allowed_egress_hosts = ["api.stripe.com", "files.stripe.com"]
shield_patterns = ["stripe_live_key", "iban", "routing_number", "crm_contact_pii"]
read_only_tools = [
  "stripe.balance.get",
  "stripe.balance_transactions.list",
  "stripe.customers.get",
  "stripe.invoices.list",
  "stripe.invoices.get",
  "stripe.subscriptions.list",
  "stripe.disputes.list",
  "stripe.events.list",
]
write_gated_tools = [
  { tool = "stripe.refunds.create", approval_category = "spend.approve", amount_field = "$.amount_usd", artifact_dir = "departments/finance/outbox/refunds" },
  { tool = "stripe.credit_notes.create", approval_category = "spend.approve", amount_field = "$.amount_usd", artifact_dir = "departments/finance/outbox/credit-notes" },
  { tool = "stripe.disputes.submit_evidence", approval_category = "spend.approve", artifact_dir = "departments/finance/outbox/disputes" },
]
forbidden_tools = [
  "stripe.payouts.create",
  "stripe.transfers.create",
  "stripe.accounts.delete",
]

[[trigger_adapters]]
id = "stripe-webhook"
source = "http-webhook"
signature_header = "Stripe-Signature"
signature_scheme = "stripe-v1-hmac-sha256"
events = [
  "invoice.payment_failed",
  "charge.dispute.created",
  "customer.subscription.deleted",
  "radar.early_fraud_warning.created",
]
default_workflow = "finance-dispute-and-dunning-triage"

[requires]
mcp = true
skills = true
credentials = true
```

### Manifest Validation Rules

✓ `ExtraManifest::validate` (`crates/ah-extensions/src/schema.rs`) enforces the
following when a connector or preset is parsed, installed or loaded. Every
table uses `deny_unknown_fields`, so a misspelled key is a parse error, not a
silently ignored one.

**Categories travel with their tables.**

- `saas-connector` requires `[connector_policy]`, and only a `saas-connector`
  may declare `[connector_policy]` or `[[trigger_adapters]]`: the three tool
  tiers are the consent boundary, so a connector without one has none, and a
  policy on any other Extension would never be enforced.
- `department-preset` requires a non-empty `depends_on` (it only bundles) and
  is mutually exclusive with `saas-connector`.

**`[connector_policy]`.**

| Field                  | Rule                                                                                                                                                     |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `department`           | Required. A lowercase slug (`finance`, `marketing`, `legal`, `ops`): letters, digits, `-`, `_`.                                                          |
| `allowed_egress_hosts` | Required, non-empty, no duplicates; each entry an exact DNS host name (below).                                                                           |
| `shield_patterns`      | Optional. Unique lowercase pattern names. Membership in the Outbound Secret Shielding registry is checked where the patterns are applied (M2), not here. |
| `read_only_tools`      | Optional. Tool names.                                                                                                                                    |
| `write_gated_tools`    | Optional. Rules `{ tool, approval_category, amount_field?, artifact_dir }`; `tool`, `approval_category` and `artifact_dir` are required.                 |
| `forbidden_tools`      | Optional. Tool names, or the single catch-all `"*"`.                                                                                                     |

- A **tool name** is one or more dot-separated segments of ASCII letters,
  digits, `_` and `-` (`stripe.refunds.create`, `cms.publish_post`). No
  wildcards other than the `forbidden_tools` catch-all.
- The three tiers are **pairwise disjoint** and each is free of duplicates: a
  tool in two tiers would have no unambiguous consent rule. The exact tool
  name is the key; nothing is matched by prefix or glob.
- `forbidden_tools = ["*"]` forbids every tool the connector does **not** list
  in `read_only_tools` (this is how `mercury-brex-treasury` is read-only at the
  protocol floor while still exposing its read tools). Because nothing outside
  the read tier can run, such a connector must declare no `write_gated_tools`.
  `"*"` is valid only in `forbidden_tools`.
- `approval_category` must be a member of the closed request-category
  vocabulary of [Organizational Context](Organizational-Context.md) **and** one
  of the three approval routes a connector tool may use: `spend.approve`,
  `publication.approve`, `legal.approve`. A misspelling, a category that does not
  exist (`requirements.approve`, `release.approve`) and a real category that is
  not an approval route (`task.create`) are each refused.
- `amount_field` is optional and is a field path of the restricted form
  `$.<key>[.<key>…]` with keys of letters, digits and `_` (`$.amount_usd`,
  `$.invoice.total_usd`): no array index, wildcard, filter or recursive
  descent, so the extracted amount is a single unambiguous value. The spend
  envelope check applies to whichever approval category the rule routes to.
- `artifact_dir` is a workspace-relative directory: not absolute, no `..`, no
  empty or non-portable path component.

**`allowed_egress_hosts` entries** are compared by string equality with the TLS
SNI and HTTP `Host` of an outbound request, so they are deliberately stricter
than DNS: lowercase ASCII letters, digits and `-` in dot-separated labels of 1
to 63 bytes that neither start nor end with `-`; the whole name at most 253
bytes; at least two labels; a last label that is not all digits (no IPv4
literal; an IP has no SNI). Refused: a URL scheme, a path, query or fragment,
userinfo, a port or IPv6 literal, an empty label (leading, trailing or doubled
`.`), an uppercase or non-ASCII character (write an internationalized name in
its `xn--` form) and **any wildcard**. A wildcard such as `*.stripe.com` would
release a credential to every subdomain, including one an attacker can
register. A system whose host varies per tenant (a Salesforce My Domain host,
`<tenant>.my.salesforce.com`) is not expressed with a wildcard. **Decision
(agent-proposed, pending human approval):** the connector declares the tenant
host as an option and lists it as the whole-entry template `${options.<key>}`
in `allowed_egress_hosts`, next to its fixed hosts (`login.salesforce.com`).
M1 does not accept such an entry: it is refused like any other non-host
string, so M1 accepts only exact, fully written host names. The Salesforce
connector milestone (M5) adds the template, with these rules: the key names a
declared `string` option; the value comes from the user or organization scope,
never a workspace file (a workspace file cannot widen where a credential is
sent); the _resolved_ value must pass the exact-host rule above and end in a
suffix the manifest declares for that option (`.my.salesforce.com`), so a
tenant name can never become an unrelated host; and the broker compares the
resolved host exactly.

**`[[trigger_adapters]]`.**

| Field              | Rule                                                                                                                                                                                |
| ------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `id`               | Required. A lowercase slug, unique within the Extension.                                                                                                                            |
| `source`           | Required, non-empty. A [Trigger Bindings](Trigger-Bindings.md) source adapter, such as `http-webhook`.                                                                              |
| `signature_header` | HTTP header name (RFC 9110 token). Declared together with `signature_scheme`, and **required when `source = "http-webhook"`**: an unauthenticated webhook delivery is not accepted. |
| `signature_scheme` | A scheme token (`stripe-v1-hmac-sha256`).                                                                                                                                           |
| `events`           | Optional. Provider event types: non-empty, without whitespace, no duplicates.                                                                                                       |
| `default_workflow` | Optional. A lowercase slug naming the workflow accepted events run.                                                                                                                 |

Polling adapters, their schedules and cursors are specified with the milestone
that implements them (Finance connectors, M4); this schema carries no polling
field yet.

## Credential Vault Acquisition and Egress Brokering

> **Status (M2):** ✓ the sealed OAuth bundle and the PKCE and device flows;
> ✓ the broker's destination lock, substitution and refresh (as a library);
> ✓ the shield registry and tokenizer; ☐ launching a session with the
> placeholder in the sandbox's environment; ☐ the broker process that terminates
> TLS for a SaaS host and hosts the relay; ☐ activating a connector's
> `shield_patterns` in the live LLM proxy path. See
> [Delivered by M2, and what is not](#delivered-by-m2-and-what-is-not).

### Vault Sealing & OAuth2 Flows (`ah credentials`)

Department SaaS connectors never read plaintext API keys from `.env` or
repository files. Credentials are acquired and sealed into the encrypted vault
(`crates/ah-vault`, `crates/ah-cli/src/credentials/service_credentials.rs`) via
two CLI flows and the WebUI **Credentials → Service Connectors** panel:

1. **API Key / Restricted Bearer Token Sealing:**
   ```text
   ah credentials add --service stripe --credential stripe-restricted-key --kind api_key --egress-host api.stripe.com
   ah credentials add --service mercury --credential mercury-read-token --kind bearer_token --egress-host api.mercury.com
   ```
   Seals the secret under a fresh per-secret DEK wrapped by the user/org UMK,
   recording the `allowed_egress_hosts` given with `--egress-host` (repeatable;
   each an exact host under the manifest rule above, never a wildcard) as the
   payload's top-level `allowed_egress_hosts`. The broker releases the secret
   only to the hosts in **both** that list and the connector manifest's
   `[connector_policy] allowed_egress_hosts`; neither can widen the other, and a
   static credential with no sealed list and no manifest list is never bound.
2. **Interactive OAuth2 PKCE / Device-Code Acquisition (`oauth_subscription`):**

   ```text
   ah credentials add --service quickbooks --credential qbo-oauth --kind oauth_subscription --client-id <ID>
   ah credentials add --service hubspot --credential hubspot-oauth --kind oauth_subscription --client-id <ID>
   ah credentials add --service salesforce --credential sf-oauth --kind oauth_subscription --client-id <ID> --egress-host acme.my.salesforce.com
   ```

   Opens the provider's OAuth2 authorization screen or prints a device code
   (see [The operator prompt](#the-operator-prompt)), exchanges the grant for a
   token set, and seals the **bundle** into the vault. The services are
   `quickbooks`, `xero`, `hubspot`, `salesforce`, `google-workspace`,
   `google-analytics` and `docusign`. There is no baked-in OAuth client: the
   operator (or organization) registers an application with the provider and
   passes its `--client-id` (and, for a confidential client,
   `AH_OAUTH_CLIENT_SECRET`). `--oauth-flow pkce|device-code` chooses the flow
   (default: PKCE when a browser is available, else device code; Xero,
   HubSpot, QuickBooks and DocuSign offer no device grant), `--scope` replaces
   the provider's read-only default scopes, `--redirect-port` fixes the loopback port for
   providers that require the redirect URI to be registered exactly, and `--egress-host` adds the exact
   API host of a per-tenant provider (required for Salesforce and DocuSign,
   whose API host is the tenant's, never a wildcard). A bundle obtained
   elsewhere can be imported as JSON with `ah credentials import --service …
--secret-file`; a bare token for one of these services is refused, because
   it could be neither refreshed nor brokered.

   **The sealed bundle.** The payload keeps the EX1 shape: `secret` is the
   **access token** (what a reader that knows only service credentials sees: the
   least powerful token), and the sibling `oauth` object holds everything else:

   | `oauth` field                               | Meaning                                                                                             |
   | ------------------------------------------- | --------------------------------------------------------------------------------------------------- |
   | `schema`                                    | `ah.service_credential.oauth.v1`.                                                                   |
   | `refresh_token`                             | The refresh token, when the provider granted offline access. Never leaves the vault and the broker. |
   | `expires_at`                                | Access-token expiry, Unix seconds.                                                                  |
   | `allowed_egress_hosts`                      | Exact hosts the access token may be sent to: the provider's API hosts plus any `--egress-host`.     |
   | `token_url`                                 | The issuer's token endpoint (`https`); used to refresh, and only to the provider's token host.      |
   | `client_id`, `client_secret`, `client_auth` | The OAuth application and how it authenticates (`body` or `basic`).                                 |
   | `scopes`, `realm_id`                        | Granted scopes; QuickBooks' company id from the redirect.                                           |

   The provider endpoints, default scopes and default API hosts are configuration
   (`service_oauth::PROFILES`) taken from each provider's public documentation.
   They have **not** been exercised against the live providers: that needs a
   registered OAuth application per provider, which is a human step. One known
   limit to check first: Google's device grant accepts only a short list of
   scopes for limited-input devices, which does not include the read-only Drive,
   Docs or Analytics defaults, so `--oauth-flow device-code` for the Google
   services is expected to be refused by the issuer until a permitted scope set
   is chosen; use PKCE.

3. **Out-of-Process Refresh & Destination-Locked Injection:**
   At session launch, when the session trust class is `third_party_no_store` (or
   when `broker_only = true` is set on the connector), the agent sandbox receives
   a synthetic broker placeholder token (`ah_broker_ref:<svc>:<cred>`), never the
   real secret. The broker's relay (`crates/ah-credential-broker/src/relay.rs`,
   with the destination rules in `destination.rs`) substitutes the real
   bearer/API token (refreshing expired OAuth2 access tokens automatically)
   **only** on outbound TLS requests whose SNI and HTTP `Host` header match the
   connector's `allowed_egress_hosts`.

#### Destination lock

A request is released a credential only when **all** of these hold, checked in
this order (an earlier failure is the one reported), before the secret is read
and before any token refresh:

1. **SNI and `Host` agree and name an allowlisted host.** Both must be present,
   there must be exactly one `Host` (or `:authority`), and after normalization
   they must be equal and a member of the policy's exact-host list. A request
   that dials one host and names another in either field is refused in both
   directions. An absolute-form request target must name the same host.
2. **Normalization is narrow and fail-closed.** Comparison is over ASCII only:
   a non-ASCII host (including every IDN U-label look-alike) is refused, not
   converted; an `xn--` label is an opaque ASCII label and equals nothing but
   itself. DNS case-insensitivity (RFC 4343) is honoured (`API.Stripe.COM` is
   `api.stripe.com`), surrounding whitespace around the `Host` value is not part
   of it, and `:443` may be written. A **trailing dot is refused** (RFC 6066 §3
   forbids it in SNI, and `host.` is a different DNS name some servers route to
   a default virtual host). Any other port, userinfo (`a@b`), IP literal,
   backslash, whitespace, control byte, `%`, wildcard or empty label is refused.
3. **Placeholders are substituted in header values only.** A placeholder in the
   request target, in a header name or in the body is refused
   (`broker_ref_outside_header_values`): substituting into a URL puts the secret
   in every access log, and into a body in whatever the API echoes back.
   Detection is case-insensitive and conservative: `AH_BROKER_REF:` is refused
   rather than ignored. A placeholder naming no binding, a malformed one, more
   than 16 per request, and a secret containing CR/LF/NUL are all refused. When
   a request names several placeholders, **every** one must be releasable.
4. **Redirects do not carry the credential off the host.** A `Location` is
   followed only when it is relative or names exactly the host the credential
   was released to (same normalization, same port rule, `https` only), for at
   most two hops, each compared with the origin and not with its predecessor.
   `https:evil.example`, `//evil.example`, `https://a@b`, backslash and tab
   tricks are refused. A redirect to a sibling host, even an allowlisted one, is
   refused: the credential was released for one host.
5. **The refresh is destination-locked too.** The refresh token is sent only to
   the issuer's token endpoint (`https`, default port, a host the connector's
   token-host list names), never to an API host; a debug build additionally
   accepts a loopback `http` issuer so tests can run a local mock, a release
   build never does.

Refresh: when the access token is within 60 seconds of `expires_at` (or absent),
the relay calls the token service once, replaces the access token, adopts a
rotated refresh token if one is issued, assumes a one-hour lifetime if the
answer states none, and asks the token service to store the new set (the CLI
re-seals it into the vault). A failed refresh refuses the request (the stale
token is **not** released), and is not retried for 5 seconds. A failure to store
is reported to the caller but the new tokens stay in memory, because a rotated
refresh token is the only live one. No issuer error body is ever carried into an
error or log: it can echo the request.

#### The operator prompt

An OAuth sign-in needs a human, and an agent can start the command. The
discipline is the operator's tmux credential rule: a command that needs the
operator's interactive credentials is never run from the agent's own
non-interactive shell and never answered through chat; it is handed to the
operator in a `tmux` split of the agent's own window, and outside `tmux` the
operator is asked to run it themselves (in Claude Code by typing
`! <command>`). The operator keeps that rule in their dotfiles
(`docs/operator-credentials-in-tmux.md`, with `fleet-campaign ask-creds` as the
split helper); this repository carries no copy, so the product behaviour is
stated here. The rules (`service_oauth::plan_operator_prompt`), decided before
any network call:

1. **A terminal is attached to stdin:** the flow runs inline, also inside tmux.
   The prompt (authorization URL, device user code) is written to **stderr**,
   never stdout, which is the result channel an agent's tool captures and
   `--json` consumers parse.
2. **No terminal, `$TMUX` set** (the command was started by an agent or script
   inside the operator's tmux session): the command **does not start and does
   not wait**. It exits non-zero with `operator_prompt_required_tmux`, naming
   the one command the operator runs in a new split of their own window
   (`tmux split-window -h -t $TMUX_PANE '…'`). The credential prompt, the
   browser and the vault passphrase prompt then happen in the operator's pane,
   not the agent's, and the agent's tool call is never left blocked on a prompt
   nobody can see.
3. **No terminal and no tmux:** `operator_prompt_required`, with the command.

The refusal text carries the flags but never a secret (a confidential
client's secret is named as `AH_OAUTH_CLIENT_SECRET`, to be exported in the new
pane, not repeated). The flag values were chosen by whoever started the
command, so every word of the command the operator is told to run is
shell-quoted, and the whole command is quoted again as the one argument
`tmux split-window` takes.

#### Delivered by M2, and what is not

Delivered: the bundle and its sealing; the PKCE and device flows; the operator
prompt rules; the broker's destination lock, placeholder substitution, refresh
and re-sealing (as the library `ah-credential-broker` exposes); the shield
registry below (as the library `ah-active-proxy` exposes).

**Not delivered, and not claimed.** Each item is outside the M2 deliverables as
written (they name `destination.rs`, `relay.rs`, `escape.rs` and the registry in
`crates/ah-active-proxy/`), and none has an owning milestone yet:

1. _Launch materialization._ Putting `ah_broker_ref:<svc>:<cred>` into the
   sandbox's environment and honouring `broker_only` is the EX4 launch path
   (`extras_launch.rs`) and is unchanged. Today EX4 resolves an
   `ah-extra-credential:<name>` placeholder to the sealed payload's `secret`
   field, which for an OAuth bundle is the **access token**: a launched session
   receives the real access token (it never receives the refresh token, which
   stays in the vault), and nothing refreshes it. Until the brokered path
   exists the destination lock protects no running session.
2. _The broker process._ No process terminates TLS for a SaaS host and calls
   `ConnectorRelay::substitute` with the `ObservedEgress` it extracts. The
   existing out-of-uid broker (`llm-api-proxy`'s `credential_broker.rs`) serves
   the four LLM provider hosts through the closed `validate_destination`
   allowlist only. Items 1 and 2 are one piece of work: a placeholder in the
   sandbox is useful only once a process substitutes it.
3. _Live shielding._ `ah-active-proxy` is not yet linked by `llm-api-proxy`
   (Active Proxy M3 and later), whose own detectors (`pattern_backstop.rs`)
   run in the live request path. Applying a connector's `shield_patterns` there
   needs a configuration surface (connector policy to proxy session) that no
   spec defines. The registry and tokenizer are what the Tool Gateway (M3) and
   that integration apply.
4. _The per-tenant host template_ `${options.<key>}` (M5); until then
   `--egress-host` records the exact tenant host.
5. _Live provider verification_ needs a registered OAuth application per provider.

These are recorded in the milestone file.

### Outbound Secret Shielding for Department Data

When department agents ingest financial statements, CRM contacts, or legal
contracts, `crates/ah-active-proxy/src/shield` applies the connector's
`shield_patterns` ([Outbound Secret Shielding](Outbound-Secret-Shielding.md)).
The registry is closed and **fails closed**: a manifest naming a pattern
outside it is refused when the patterns are applied, never ignored.

| Pattern                  | Detects                                                                                                                                                                                                                                                                                         | Precision / recall trade-off                                                                                                                                                                                                                                                                 |
| ------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `iban`                   | IBANs, electronic or grouped by four.                                                                                                                                                                                                                                                           | ISO 13616 registry country and length **and** the MOD 97-10 check (check digits 02-98): a random identifier matches with probability about 1/97 after the structural filters. A country added to the registry later is a false negative until the table is extended.                         |
| `routing_number`         | US ABA routing numbers (nine digits).                                                                                                                                                                                                                                                           | Federal Reserve routing-symbol range **and** the 3-7-1 checksum, no context required; about 4% of unlabelled nine-digit numbers pass, and are tokenized. Accepted: a routing number next to an account number is what payment fraud needs.                                                   |
| `tax_id_ein_ssn`         | EIN (`dd-ddddddd`, valid campus prefix), SSN/ITIN (`ddd-dd-dddd`, SSA/IRS structure rules), and a bare nine-digit number **only** after a label (`EIN`, `SSN`, `TIN`, `tax id`, `social security`, …).                                                                                          | No checksum exists for EIN/SSN, so format alone is accepted for the formatted shapes (a part number shaped `12-3456789` is tokenized); an unlabelled bare SSN is missed. VAT and non-US tax ids are not covered.                                                                             |
| `stripe_live_key`        | `sk_live_…`, `rk_live_…` (restricted) and `whsec_…` webhook secrets.                                                                                                                                                                                                                            | Live-mode secrets only, body of at least 20 (24) alphanumerics, so the documentation literal `sk_live_` and short strings are not matched. Test-mode and publishable keys are public or harmless and are not matched.                                                                        |
| `crm_contact_pii`        | Email addresses, phone numbers, and structured contact fields (`firstname`, `lastname`, `email`, `phone`, `address`, …) in JSON tool output (a value under such a key is shielded whatever its JSON type: string, number, or each element of an array; object keys themselves are not scanned). | Emails: ASCII addr-spec with a valid domain (internationalized addresses are missed). Phones: only `+` followed by 8-15 digits, or North American `(ddd) ddd-dddd` / `ddd-ddd-dddd`; a bare digit run is never a phone. Company names, lifecycle stages and aggregate metrics are untouched. |
| `contract_signatory_pii` | Signatory names in signature blocks (`By:`, `/s/`, `Signed by:`, `Authorized Signatory:`, and `Name:` near a block cue), and structured signer fields (`signerName`, …).                                                                                                                        | A name has no checksum: heuristic. Two to five name tokens, capitalised or all-caps, no corporate suffix; titles are not tokenized. Structured fields are exact; free text is best effort.                                                                                                   |

Coverage boundaries, stated so they are not assumed: bank **account** numbers
that are not IBANs, SWIFT/BIC codes, VAT numbers, wire instructions and
contract dollar figures (`shield_pricing_terms`) have no pattern in the
registry and are not shielded by M2. A connector that handles them must not
claim shielding for them.

- **Tokens are the engine's, not typed.** A value becomes the neutral
  `[AH_TKN_<12 hex>]` token of the Outbound Secret Shielding engine: unique per
  value, stable for the session, not derived from the value, and carrying no
  sensitive-type word (a typed placeholder such as `<AH_BANK_ACCT_01>` names the
  data class to the provider and can provoke a refusal, which is why the
  engine's design excludes it). The model still reasons about _which_ contact
  or account by token identity.
- **Reversible only where the trust class allows.** In a trusted-local session
  the response path restores the original bytes. In a `third_party_no_store`
  session rehydration is absent by type: the restoring method requires the
  `TrustedLocalWitness` that class cannot obtain, and the runtime-dispatch
  helper returns a typed refusal. Values then resolve only inside the egress
  broker at the moment of use.
- **Bounded and fail-closed.** A body above 8 MiB, or JSON nested deeper than
  128 levels, is refused with a typed error rather than forwarded unscanned.
  Real values are held only in zeroize-on-drop buffers; the value-to-token index
  is keyed by a keyed hash, and `Debug` shows counts only.
- **Reporting carries no value.** Counts are per pattern, and the audit id is the
  static `pattern:<name>` (Outbound Secret Shielding § Security and audit).

## Read-Only Default vs. Write-Gated Tool Policies

Every tool exposed by a Department SaaS Connector is governed by a three-tier
classification in `[connector_policy]`:

1. **`read_only_tools` (Immediate Execution):**
   Tools that only query or export state (`*.list`, `*.get`, `*.search`,
   `*.export`, `*.report`) run without human interruption. Their structured
   outputs are written to the workspace's versioned artifact inbox (e.g.,
   `departments/finance/inbox/`, `departments/marketing/inbox/`,
   `departments/legal/msas/`) so `@coordinator` and `@spec-index` can index them.
2. **`write_gated_tools` (Intercepted → Approval Proposal):**
   Tools that mutate external state or send outward communications are
   **structurally blocked from direct execution**. When an agent invokes a tool
   listed in `write_gated_tools`:
   - The Connector Tool Gateway (`crates/ah-cli/src/extras/` and
     `crates/ah-rest-server/`) validates the tool arguments against the schema.
   - It writes a deterministic Markdown proposal artifact into the configured
     `artifact_dir` (e.g., `departments/finance/outbox/refunds/prop_01J...md`)
     containing the exact API payload, a human-readable summary/diff, the
     requesting session ID, and the cited supporting documents.
   - It evaluates `OrgContext::escalation_chain(approval_category)`
     (`spend.approve`, `publication.approve`, or `legal.approve`) and
     `OrgContext::spend_envelope` (when `amount_field` is present).
   - It queues a `DraftApproval` notification in the approver's Inbox / preferred
     channel and returns a structured `{ "status": "proposal_queued",
"proposal_id": "prop_...", "artifact_path": "..." }` result to the agent so
     the session can finish cleanly without hanging.
   - When the human approver clicks **Approve** (or runs `ah proposals approve
<id>`), the server's shared operation executor (`Graph-Workflows.md` GW2)
     executes the external API call once with an idempotency key and appends the
     receipt to the proposal artifact.
3. **`forbidden_tools` (Hard Refusal):**
   High-risk irreversible operations (initiating bank wires, deleting production
   accounts, bulk-purging CRM contacts) are rejected at the Tool Gateway regardless
   of role grants.

## Catalog of Built-In Department SaaS Connectors

### 1. Finance & Billing Connectors (`--with finance-suite`)

| Connector ID            | External System       | Auth Kind (`ah credentials`)          | Read-Only Capabilities (Default)                                                                                       | Write-Gated Capabilities (`spend.approve`)                                                             | Webhook / Polling Triggers                                                                                           |
| ----------------------- | --------------------- | ------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------- |
| `stripe-finance`        | Stripe Billing & Core | `api_key` (`rk_live_...` restricted)  | Balance, payouts, invoices, subscriptions, MRR/ARR cohorts, churn reasons, disputes, Radar fraud warnings              | Credit notes, customer refunds (with `$.amount_usd` spend-envelope check), dispute evidence upload     | `Stripe-Signature` HMAC webhook: `invoice.payment_failed`, `charge.dispute.created`, `customer.subscription.deleted` |
| `quickbooks-accounting` | QuickBooks Online     | `oauth_subscription` (Intuit OAuth2)  | Chart of accounts, general ledger, trial balance, P&L, balance sheet, vendor bills, uncategorized bank feed items      | Draft journal entries, vendor bill categorization proposals, draft customer invoices                   | Intuit HMAC webhook + scheduled `0 6 * * *` uncategorized-transaction poll                                           |
| `xero-accounting`       | Xero Accounting       | `oauth_subscription` (Xero OAuth2)    | Bank transactions, multi-currency FX ledger, aged payables/receivables, tracking categories, tax summary reports       | Draft bill creation, bank rule match proposals, draft credit notes                                     | `x-xero-signature` HMAC webhook (`INVOICE.UPDATED`, `BANKTRANSACTION.CREATED`)                                       |
| `mercury-brex-treasury` | Mercury & Brex        | `bearer_token` (read-only API tokens) | Checking/treasury account balances, daily settlement statements, corporate card receipts, burn rate & runway telemetry | **None** (`forbidden_tools = ["*"]` for all wire/ACH/transfer mutations; strictly read-only by design) | Scheduled `0 5 * * *` statement export into `departments/finance/inbox/` + large-debit alert trigger                 |

### 2. Marketing, Growth & CRM Connectors (`--with marketing-suite`)

| Connector ID                      | External System                     | Auth Kind (`ah credentials`)              | Read-Only Capabilities (Default)                                                                                                 | Write-Gated Capabilities (`publication.approve`)                                                            | Webhook / Polling Triggers                                                                                  |
| --------------------------------- | ----------------------------------- | ----------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| `hubspot-crm`                     | HubSpot CRM & Marketing Hub         | `oauth_subscription` or `bearer_token`    | Contacts, companies, deals, pipeline velocity, stage conversion funnels, email campaign engagement metrics                       | Deal stage transitions, contact note/task logging, marketing email draft creation & sequence enrollment     | `X-HubSpot-Signature-v3` webhook: `deal.propertyChange`, `contact.creation`, `form.submission`              |
| `salesforce-crm`                  | Salesforce Sales Cloud              | `oauth_subscription` (Connected App PKCE) | Bounded SOQL read queries (`Account`, `Opportunity`, `Contact`, `Task`), pipeline hygiene audits, renewal risk summaries         | Opportunity stage/next-step update proposals, call-prep briefing notes attached to records                  | Salesforce Platform Event / CDC polling adapter on `OpportunityChangeEvent`                                 |
| `google-analytics-search-console` | Google Analytics 4 & Search Console | `oauth_subscription` (Google OAuth2)      | GA4 acquisition/conversion funnels, landing-page bounce rates, Search Console keyword impressions, CTR regressions, crawl errors | **None** (pure telemetry & SEO/GEO intelligence connector feeding `specs/Marketing/` and `llms.txt` audits) | Scheduled `0 7 * * *` CTR/traffic anomaly detector triggering `marketing-ops-cycle`                         |
| `cms-social-publisher`            | Ghost, WordPress, Webflow, X, LI    | `api_key` / `oauth_subscription`          | Existing posts, sitemap inventory, scheduled queue status, post engagement analytics, broken-link verification                   | Staging draft upload (unrestricted preview) + live publication to production CMS or social channels         | Post-publish engagement poll (`+2h`, `+24h`, `+7d`) feeding outcomes back into the Marketing knowledge base |

### 3. Legal, Ops & Knowledge Connectors (`--with legal-suite`)

| Connector ID              | External System                | Auth Kind (`ah credentials`)            | Read-Only Capabilities (Default)                                                                                                  | Write-Gated Capabilities (`legal.approve` / `publication.approve`)                                     | Webhook / Polling Triggers                                                                                   |
| ------------------------- | ------------------------------ | --------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------ |
| `google-workspace-docs`   | Google Docs, Drive & Sheets    | `oauth_subscription` (Google Workspace) | Read shared folders, export Docs as Markdown with comment threads and suggested edits, read Sheets financial/ops tables           | Propose tracked-change replies/suggestions on Google Docs (`legal.approve` for legal folders)          | Drive `changes.watch` push notification / polling cursor on designated intake folders                        |
| `notion-knowledge`        | Notion Workspaces & Databases  | `bearer_token` / `oauth_subscription`   | Read pages, query structured databases (vendor registries, compliance checklists, product roadmaps), mirror to workspace Markdown | Propose page updates or database row mutations synchronized from committed workspace specs             | Notion database `last_edited_time` cursor poll into `departments/ops/`                                       |
| `docusign-pandadoc-legal` | DocuSign eSignature & PandaDoc | `oauth_subscription` / `api_key`        | List envelopes/documents, download counterparty MSAs/DPAs/NDAs into `departments/legal/msas/`, extract clause deviations          | Create draft envelope from approved template, send redlined counterparty response or signature request | `X-DocuSign-Signature-1` / PandaDoc HMAC webhook: `envelope-sent`, `envelope-completed`, `envelope-declined` |

### Department Preset Bundles

For convenience, three meta-extensions (`categories = ["department-preset"]`,
using `depends_on` from [Enabled Practices](Enabled-Practices.md)) enable an
entire department's connector stack at once:

- `--with finance-suite` → enables `stripe-finance`, `quickbooks-accounting`,
  `mercury-brex-treasury`, and the `accounting-operations` practice.
- `--with marketing-suite` → enables `hubspot-crm`,
  `google-analytics-search-console`, `cms-social-publisher`, and the
  `marketing-operations` practice.
- `--with legal-suite` → enables `docusign-pandadoc-legal`,
  `google-workspace-docs`, and `notion-knowledge`.

## CLI, REST, and WebUI Surface

### CLI (`--with <connector>` and `ah proposals`)

```text
# Launch an agent session with specific SaaS connectors enabled
ah claude --with stripe-finance --with mercury-brex-treasury "Reconcile October Stripe payouts against Mercury settlements"
ah codex --with marketing-suite "Audit Search Console CTR regressions and draft a Ghost blog update"

# Initialize a workspace with a template and department connectors
ah workspace init --template finance-and-legal --with finance-suite --with legal-suite

# Inspect and act on write-gated SaaS tool proposals
ah proposals list [--department <dept>] [--status pending|approved|rejected] [--json]
ah proposals show <PROPOSAL_ID>
ah proposals approve <PROPOSAL_ID> [--note <TEXT>]
ah proposals reject <PROPOSAL_ID> --note <REASON>
```

### `--with` Selection

✓ `--with <CONNECTOR>` is the existing per-launch `--with <EXTENSION>` of
[Extensions](Extensions.md) (repeatable; `name[@version][:key=value,…]`), on
every surface that takes it: `ah claude|codex|… --with`, `ah agent start
--with`, `ah task create --with`, the REST `extras.with` of a task, and
`ah workspace init --template … --with` (also `ah repo init --template`). All
of them resolve a name through the same layered store (installed Extensions over
the built-ins) and the same expansion
(`ah_extensions::with_selection::expand_connector_selection`):

1. **Expansion.** A requested `saas-connector` or `department-preset` Extension
   brings its **transitive `depends_on` closure**: `--with finance-suite`
   selects `finance-suite`, `stripe-finance`, `quickbooks-accounting`,
   `mercury-brex-treasury` and the `accounting-operations` practice, and
   whatever those depend on in turn. The result is deterministic (the requested
   references in the order given, then dependencies depth first, each manifest's
   `depends_on` in declaration order), deduplicated by Extension name (an
   explicitly requested reference such as `stripe-finance@1.2.0` wins over the
   bare dependency name) and cycle-safe (a name already visited is not expanded
   again). `--with` of any other Extension is not expanded: its unmet
   `depends_on` is still refused by the final enablement-resolution step.
2. **Fail closed.** A name no store resolves, or a `depends_on` Extension of a
   requested connector or preset that no store resolves, is refused **before
   anything is materialized or any credential is injected**, with an error that
   lists the known Extensions. There is no "ignore unknown connector" mode. At
   most 64 `--with` entries are accepted per launch or task request (a larger
   request is refused before any lookup), so an untrusted REST body cannot make
   the expansion do unbounded work.
   (`ah workspace init --with` keeps its one pre-existing allowance: a
   connector the chosen template recommends but that is not installed yet is
   recorded in `workspace_template.connectors` and not enabled.)
3. **Then the ordinary pipeline.** The expanded set goes through the unchanged
   enablement resolution: `--without` still removes a name and wins, the
   disabled-state and paid-SKU clamps and the monotonic policy floor still
   apply (a connector holds credentials and an MCP server, so a workspace file
   cannot self-grant it), and the final step still refuses a preset whose
   member was removed with `--without`.
4. **Materialization.** The effective connector's skills, MCP servers and
   credential declarations are materialized exactly as for any Extension.
   Enforcement of its `[connector_policy]` (egress lock, secret shielding, the
   tool gateway and proposals) is delivered by later milestones (M2, M3); until
   then the policy is validated and carried, not enforced.

The connector and preset Extensions themselves are packaged by M4-M6; before
that, `--with <connector>` works for any installed Extension of those
categories.

### WebUI Surface

1. **Marketplace & Settings → Department Connectors Tab:**
   Filters Extensions by `categories = ["saas-connector", "department-preset"]`,
   grouped into **Finance & Billing**, **Marketing & CRM**, and **Legal &
   Knowledge**. Each card displays its vault credential health badge (`Connected`,
   `Token Expired`, `Needs Setup`), active access policy (`read-only` vs.
   `write-gated`), allowed egress hosts, and a one-click **Configure Credentials**
   wizard.
2. **Inbox & Proposals Queue (`webui/app/src/routes/(app)/`):**
   Write-gated tool calls (e.g., a proposed $150 Stripe refund, a QuickBooks
   adjusting journal entry, a CMS blog post, or a DocuSign MSA redline) render
   rich domain-specific diff cards showing the exact API parameters, the
   requesting agent session, the required authority badge (`spend.approve`,
   `publication.approve`, `legal.approve`), the remaining role spend envelope,
   and **Approve & Execute** / **Reject with Feedback** actions.

## Cross-References

- [Extensions](Extensions.md) — `extension.toml` manifest schema, `depends_on`, options, and credential injection
- [Workspace Templates](Workspace-Templates.md) — `solo-full-company`, `marketing-and-docs`, and `finance-and-legal` templates that recommend these connectors
- [Organizational Context](Organizational-Context.md) — `spend.approve`, `publication.approve`, and `legal.approve` authority grants and escalation chains
- [Credentials Management](Credentials-Management.md) — `ah credentials add --service` vault storage and encryption
- [Outbound Secret Shielding](Outbound-Secret-Shielding.md) — reversible PII/secret tokenization in the MITM proxy
- [Trigger Bindings](Trigger-Bindings.md) — inbound webhook verification and polling cursors
- [Accounting-Operations](../ah-lib/skills/Accounting-Operations.md) & [Marketing-Operations](../ah-lib/skills/Marketing-Operations.md) — department operating loops

## Implementation

Delivered so far (M0 to M2; the tool gateway, proposals, triggers and the
packaged connectors are later milestones):

- Manifest schema, validation and `--with` selection: [`crates/ah-extensions/src/schema.rs`](../crates/ah-extensions/src/schema.rs), [`crates/ah-extensions/src/with_selection.rs`](../crates/ah-extensions/src/with_selection.rs)
- The exact-host rule shared by the manifest and the broker: [`crates/ah-domain-types/src/egress_host.rs`](../crates/ah-domain-types/src/egress_host.rs)
- OAuth sign-in, the sealed bundle and the broker hand-off: [`crates/ah-cli/src/credentials/service_oauth.rs`](../crates/ah-cli/src/credentials/service_oauth.rs), [`crates/ah-cli/src/credentials/service_credentials.rs`](../crates/ah-cli/src/credentials/service_credentials.rs)
- Destination lock: [`crates/ah-credential-broker/src/destination.rs`](../crates/ah-credential-broker/src/destination.rs); placeholder substitution and refresh: [`crates/ah-credential-broker/src/relay.rs`](../crates/ah-credential-broker/src/relay.rs)
- Shield registry and tokenizer: [`crates/ah-active-proxy/src/shield/`](../crates/ah-active-proxy/src/shield/)

## Key Integration Tests

- [`service_credentials.rs`](../crates/ah-cli/src/credentials/service_credentials.rs) `test_service_credential_oauth_bundle_seals_and_refreshes_in_broker`: PKCE sign-in against a loopback mock issuer, sealing, out-of-process refresh of an expired token with rotation re-sealed, and no refresh token in anything the sandbox is given
- [`destination.rs`](../crates/ah-credential-broker/src/destination.rs) `test_egress_broker_refuses_credential_substitution_on_non_allowlisted_host`, and the SNI/Host, case, trailing-dot, punycode, userinfo and redirect tables beside it
- [`escape.rs`](../crates/ah-credential-broker/src/escape.rs) `test_department_shield_patterns_tokenize_iban_ein_and_crm_pii`: department data is tokenized before the outbound LLM request and cannot be rehydrated in a `third_party_no_store` session
