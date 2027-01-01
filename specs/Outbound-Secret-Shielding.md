---
title: Outbound Secret Shielding
status: Draft
last_updated: 2026-11-05
---

<!-- cspell:words aidlp Skyflow Protecto bijective Corasick Deanonymize unscannable rehydrator bakeoff undecodable iban zstd uncoded -->

# Outbound Secret Shielding

## Overview

Secret shielding is a help against accidental disclosure. It doesn't cover every launch or every request, so don't rely on it to keep a secret from a model provider.

Outbound Secret Shielding keeps **local, project-specific secrets** — API keys,
passwords, private keys, connection strings — from reaching the third-party LLM
provider, while keeping the agent as functional as its **session trust class**
allows. The Agent Harbor MITM proxy **reversibly tokenizes** secret values in LLM
traffic: it replaces a real secret with a stable placeholder on the request to the
provider. Whether the placeholder is ever restored to the real value on the way
back to the agent depends on the trust class — restoration is a **trusted-session
convenience, not a universal behavior** (see
[Session trust class and untrusted-session behavior](#session-trust-class-and-untrusted-session-behavior)).

```
trusted-session (rehydration ON):
agent ──request: prompt contains REAL secret──▶ PROXY ──secret → placeholder──▶ LLM provider
agent ◀──restored: placeholder → REAL secret──  PROXY ◀──response w/ placeholder── LLM provider

untrusted third_party_no_store session (rehydration OFF, structurally):
agent ──request: prompt contains PLACEHOLDER──▶ PROXY ──placeholder passthrough──▶ LLM provider
agent ◀──placeholder stays placeholder───────  PROXY ◀──response w/ placeholder── LLM provider
                                                                     └─ real value substituted only
                                                                        inside the out-of-process
                                                                        egress broker at use
```

In a shielded request the provider sees placeholders in place of the values the
proxy knows. In a **fully trusted local
session** the agent keeps working with real values because the proxy
**rehydrates** placeholders on the response path — when the model emits a tool
call such as "write this key to `config.yaml`," the agent receives and writes the
_real_ secret, not a redaction marker. In an **untrusted `third_party_no_store`
session** rehydration-to-agent is disabled by type and configuration: the agent
never holds cleartext, and secrets are resolved to their real value only inside a
trusted out-of-process egress broker at the moment of use.

## Why this is not redaction, and not credential brokering

- **Not DLP redaction.** Tools that replace secrets with an irreversible
  `[REDACTED]` marker (e.g. LiteLLM's secret-detection guardrail, aidlp, AI
  Security Gateway) break the agent: once a secret is destroyed it cannot be used
  in a subsequent tool call. Shielding is **reversible** — the placeholder is
  swapped back to the real value before the agent acts on the response.
- **Not credential brokering.** Brokering protects the _provider auth credential_
  the agent uses to call the LLM, injecting it outbound so the agent never holds
  it. That concern is already handled by Agent Harbor's proxy-side credential
  management (see [Credentials-Management](Credentials-Management.md) → _Runtime
  Credential Switching_). Shielding protects _unrelated local secrets that happen
  to enter the agent's context_ from being disclosed to the provider. The two are
  orthogonal and can both be active.

The reversible tokenize→detokenize pattern is the hallmark of LLM data-privacy
gateways (Skyflow LLM Privacy Vault, Private AI, Protecto); Agent Harbor
implements it inline in the MITM proxy it already runs in front of every
monitored agent.

## Threat model

The adversary depends on the **session trust class**:

- **Trusted local session (`inadvertent inclusion`).** The agent and its outputs
  are trusted; the adversary of interest is _inadvertent inclusion_ of secrets in
  prompts/tool-results. Reversible rehydration-to-agent is available here.
- **Untrusted `third_party_no_store` session (`malicious agent`).** A third party
  can influence the agent (prompt injection, adversarial tool data), so the agent
  itself is treated as **hostile** and is an **obfuscation oracle**: any design in
  which the agent can obtain cleartext is broken, because the model can encode,
  chunk, or transform the secret past any egress content scan. For this class the
  agent is **denied cleartext by construction** (see below), not merely by a scan.
  This trust class is now explicitly **in scope**, not deferred to sandbox egress
  controls.
- **Trust boundary:** the proxy already terminates TLS and sees plaintext LLM
  traffic; it is the same trust boundary that already parses requests for token
  usage and tool-use. The value↔placeholder map lives only in proxy memory for
  the session, and — for the untrusted class — only inside the egress broker, never
  reachable from the agent's address space or its readable state.
- **Out of scope:** secrets the model is explicitly asked to _generate_. Secrets
  the agent sends to non-LLM endpoints are covered by sandbox egress policy for the
  trusted class, and by the egress-broker + relay backstop for the untrusted class.

## Session trust class and untrusted-session behavior

Shielding behavior is selected by the session's **trust class**, which is fixed at
launch and (for third-party grants) is part of the non-overridable policy floor
(see [AHR-Event-Fusion → Monitoring Modes and Capabilities](AHR-Event-Fusion.md#monitoring-modes-and-capabilities)
and
[Third-Party-Web-Integration → policy floor](../platform/specs/Third-Party-Web-Integration.md#third-party-grant-policy-floor-non-overridable)).

| Trust class            | Agent sees cleartext?             | Response rehydration-to-agent | Secret resolution point                             |
| ---------------------- | --------------------------------- | ----------------------------- | --------------------------------------------------- |
| Trusted local          | Yes (agent + outputs are trusted) | Available (opt-in)            | In proxy, on the response path                      |
| `third_party_no_store` | **Never**                         | **Disabled by type/config**   | Only inside the out-of-process egress broker at use |

For a `third_party_no_store` session the following hold and are **not overridable**
by CLI flags, repo/repo-user config, or environment:

- **Placeholder-only agent environment.** The agent process tree receives
  **placeholder-valued** environment variables and **overlay/masked secret files**
  (a mount/overlay whose secret-bearing regions contain placeholders, not the real
  bytes) instead of the raw secret sources. Real `.env`, key material, and
  credential files are **not** mounted into the agent's namespace.
- **No direct access to real secret sources.** The agent is denied read access to
  the real secret stores, files, and environment the shielding manifest draws from;
  those are visible only to the proxy and the egress broker, which run
  **out-of-process** from the agent.
- **Resolve-at-use only.** A placeholder is resolved to its real value **only inside
  the trusted egress broker at the moment of use** for a **vetted destination**
  (e.g. an authenticated-HTTP-request broker tool that consumes `<SECRET_1>`,
  substitutes the real value into the outbound request it makes itself, and never
  returns the plaintext or the raw response body to the agent's readable state).
- **Rehydration-to-agent is structurally impossible.** The response-path
  `placeholder → real` rewrite is **absent by type and configuration** for this
  class — there is no code path and no config that can enable it. Every
  agent-readable surface (shell env, files, memory, model I/O, tool results, and the
  site-facing `/tp/{cid}/relay` event stream) carries placeholders only.
- **Relay backstop still applies.** The irreversible streaming placeholder/secret
  scan at the MCP-relay boundary (below and in
  [LLM-Request-Capture → Outbound Secret Shielding](LLM-Request-Capture.md#outbound-secret-shielding))
  remains a defense-in-depth backstop; with placeholders-only there is normally no
  cleartext to catch, but the scan stays to catch any residual real value.

Fail-closed: if placeholder-only env, overlay/masked secret files, or the
out-of-process egress broker cannot be established for a `third_party_no_store`
session, the session **fails launch** rather than exposing real secret sources to
the agent.

## Detection model

Shielding decides what to tokenize from two sources. Known values are primary;
patterns are a backstop.

### Known values (primary — reliably reversible)

The project declares the secret values to protect via a manifest (see
_Configuration_). The proxy loads the exact secret strings at session start from:

- **Files / globs** — e.g. `.env`, `~/.aws/credentials`, `**/*.pem`, `**/id_rsa`.
  The proxy extracts candidate secret values (whole-file for key material;
  value side of `KEY=VALUE` for dotenv-style files).
- **Environment variables** — named variables whose values are shielded.
- **Explicit values / secret-store references** — literals (discouraged inline)
  or references resolved through the same secret stores listed in
  [Credentials-Integration-Guide](Credentials-Integration-Guide.md).

Known values give a **bijective** value↔placeholder mapping, so every occurrence
round-trips deterministically. A `min-length` / entropy floor avoids tokenizing
trivially short or low-entropy declared values that would over-match benign text.

### Pattern / entropy backstop (best-effort)

A detect-secrets-style detector (regex signatures for common key formats plus a
Shannon-entropy heuristic) scans outbound bodies for **undeclared** secrets. On a
hit above the confidence threshold the proxy mints a placeholder, records the
value↔placeholder pair in the session map (so that instance round-trips), and
emits a detection event so the user can promote the value to the manifest. Pattern
detection is inherently incomplete and may false-positive; it never replaces the
known-value path.

### Department pattern registry (Department SaaS Connectors)

A connector extension declares `shield_patterns` (`specs/Department-SaaS-Connectors.md`
§ "Outbound Secret Shielding for Department Data"), and those names select
detectors from a **closed registry** in `crates/ah-active-proxy/src/shield`:
`iban`, `routing_number`, `tax_id_ein_ssn`, `stripe_live_key`, `crm_contact_pii`
and `contract_signatory_pii`. They protect _department data_ (bank identifiers,
taxpayer ids, customer contact PII, counterparty signatories) rather than
developer secrets, but they run through the same engine rules:

- Every detected value becomes the neutral `[AH_TKN_<12 hex>]` token described
  above, so a department token is indistinguishable in shape from a secret token
  and one response rehydrator handles both.
- The detectors that have a checksum or registry (`iban`: ISO 13616 length and
  MOD 97-10; `routing_number`: Federal Reserve range and the 3-7-1 checksum)
  validate it, so they are precise without a context word; the ones without
  (`tax_id_ein_ssn`, `crm_contact_pii`, `contract_signatory_pii`) are format and
  context based and say so in the Department spec's trade-off table.
- A name outside the registry is a launch-time error, not an ignored entry: a
  pattern that silently does not run is worse than none.
- The restoring direction needs a `TrustedLocalWitness`. The tokenizer in the
  registry crate therefore has no code path that returns a real value for a
  `third_party_no_store` session; it returns a typed refusal.

**In the session's LLM proxy** (Department SaaS Connectors M7f, operator
decision E). The launch passes the union of the session's connectors'
`shield_patterns` to `llm-api-proxy raw-tls-mitm-launch` as repeatable
`--shield-department-pattern <name>` flags (separate from the boolean
`--shield-patterns` backstop toggle); the proxy resolves them in the registry
before any side effect and refuses to start on an unknown name.

- **One map.** The registry's detectors and JSON walk run over the parsed
  request body after the known-value transform and the backstop, and mint each
  detected value into the session's single `PlaceholderMap` (the walk takes
  the map through a `TokenMinter`). The response rehydrator built over that
  map therefore restores department and secret tokens alike, in a
  trusted-local session only; a value already replaced by a token is not
  tokenized again.
- **Strict.** With any department pattern the session's mode is `strict`
  whatever `[secret-shielding] mode` says (shielding is active even when the
  mode is `off`): an unparseable body, one over 8 MiB or one nested deeper
  than 128 levels is blocked, as is a content-coded body the proxy cannot
  decode (blocked in every mode, § Content-coded request bodies).
- **Events.** Each pattern's request-direction hits are one `SecretShielded`
  event named by the static `pattern:<name>`.
- A launch whose connectors declare patterns is refused when its LLM traffic
  does not pass through this proxy, and in a `third_party_no_store` session the
  Connector Tool Gateway refuses a tool call whose arguments carry a token
  (`specs/Department-SaaS-Connectors.md` § Where the patterns run).
- **Every launch path.** The side that starts the agent derives the patterns
  from the session's own Extension selection (the set it resolved, or the
  selection a hand-off delivered) and passes them to the proxy it wraps the
  agent in; every side resolves them with one shared function
  (`ah_extensions::gateway_launch::connector_shield_patterns`), so an unknown
  name refuses the launch wherever it is found, and a hand-off that cannot
  deliver the selection refuses the task (Department SaaS Connectors M8). The
  local `ah <agent>` launch and a task the REST server launches itself (whose
  launcher is handed the task's pattern-declaring connectors) do so, and so,
  since 2026-12-04 (Department SaaS Connectors M7f slice S2), does a task an
  image starting point hands to a remote REST access point, whose hand-off
  delivers the selection to a server that launches it as its own. A task an
  image starting point may run in a delegated cloud VM, a launch on a remote
  executor (`--sandbox-type devcontainer` or `vm`) and a role's Extension set
  still refuse such connectors before any side effect of the launch, because
  their hand-off does not deliver the selection yet. A hosted placement
  (`ah agent start --executor` against a server) is not shielded either: it
  does not deliver the selection to its executor, so none of its connectors
  runs there. M7f slice S3 lifts those refusals, and shields the hosted
  placement, once M8 delivers the selection.

## Tokenization engine

- **Session map.** A per-session bijective map between each secret value and a
  stable placeholder token. Stability across the whole session keeps model
  behavior consistent and preserves Anthropic prompt-cache prefixes (the same
  secret always tokenizes to the same bytes).
- **Placeholder format.** A **neutral, opaque, unique, ASCII** token — e.g.
  `[AH_TKN_a8k2c3d4]` — one stable token per distinct secret value. Three
  properties matter, each grounded in prior-art evidence (see _Prior art_ below):
  1. **Unique per value, not generic.** Deterministic per-value tokens preserve
     model output quality far better than collapsing everything to a generic
     `[SECRET]`/`[REDACTED]` label, and they are what makes reversal unambiguous.
  2. **Neutral label — do not name the sensitive type.** A token that advertises
     "secret"/"api-key"/"password" can trip the model's safety filters into
     refusals; the token should carry no sensitive-context word.
  3. **Plain ASCII, simple separators.** Alphanumeric with `_`/`-` inside ASCII
     brackets survives sub-word tokenization more reliably than ornate Unicode
     delimiters, which fragment into many sub-tokens and are likelier to be
     reformatted.

  The token is **not derived from the secret value** (no hash of the secret in
  the token), so nothing about the secret leaks to the provider; the value↔token
  map is held only in proxy memory. The exact production format is finalized with
  metrics (see _Limitations_).

- **Request path (real → placeholder).** Operates on the already-parsed provider
  request body (see [LLM-Request-Capture](LLM-Request-Capture.md)): system prompt,
  messages, tool-result content, and tool-call inputs. Exact occurrences of known
  values are replaced via multi-pattern matching (Aho-Corasick) for speed;
  pattern-detected values are replaced in the same pass.
- **Response path (placeholder → real).** Operates on the response body and on
  **streaming SSE chunks**. Placeholders are replaced back with the real value
  before the bytes reach the agent. A tail-buffer at least as long as the maximum
  placeholder length is retained across chunk boundaries so a placeholder split
  across two SSE frames is still restored.

## Modes

| Mode     | Behavior                                                                                                                                                                    |
| -------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `off`    | No shielding.                                                                                                                                                               |
| `on`     | Best-effort: tokenize known values and pattern hits; if a body cannot be parsed/scanned, forward it and record a degraded event.                                            |
| `strict` | Fail-closed: if an outbound body cannot be fully scanned (unparseable, unknown content-type, detector error), the request is **blocked** rather than risk leaking a secret. |

Nobody can choose `strict`: a launch that asks for it is refused (the next
section). The proxy scans in that way for the department patterns of a session's
connectors alone (§ Department pattern registry), which are not a mode anybody
declared; such a launch is not refused for them.

In both `on` and `strict`, a request body declaring a content coding the proxy
cannot decode is blocked (§ Content-coded request bodies).

## Launches that are refused

A launch ends before it writes, sends or starts anything when the shielding
somebody asked for would not be what the agent gets. The message names the place
that asks and no value. `off` asks for nothing.

- **`strict`, wherever it is set**: `--secret-shield`, `AH_SECRET_SHIELD_MODE`,
  the `--config` file, any configuration file, the administrator's file included,
  and the settings of the organization, team, workspace or repository on the
  server. A lower value beside it, also one that wins the merge or pins the key,
  changes nothing. A word that is no mode, and a configuration layer that cannot be
  read or that names the shield and cannot be used, are treated alike; only a
  system file this user may not read is reported and passed over.
- **Shielding that is `on` for an agent no masking proxy wraps**:
  `--no-monitoring`; request capture that is off, or whose wrapper cannot be built
  on this host; a proxy of the launch's own (`--llm-api-proxy-url`), which is not
  asked for anything; the remote LLM proxy; a session on another computer's
  server, on an executor or in a guest; and an agent `ah` starts by its own program: `ah ask` and the other
  questions to agents, the resume of an archived session, `ah agent record` with
  an agent's program, the access point's ACP adapters and cloud sessions.
  Here `--secret-shield off` lifts the `on` of the configuration, not that of
  the variable; where a proxy wraps the agent, the configuration's `on` stays.
  A launch from inside a captured session gets no proxy of its own, and
  the session's proxy knows neither its provider nor what it declares. That no
  wrapper can be built, or that the configuration selects the remote LLM proxy, is
  known only once the launch is prepared: such a launch ends before its agent
  starts.
- **Shield settings the launch does not carry to the proxy**: `--secret-shield`,
  `--shield-secret`, `--shield-from` and `--shield-patterns` where the session is
  created on a server, or without recording unless the configuration or the
  variables hold the same; and a mode in `AH_SECRET_SHIELD_MODE` for a supervised
  launch or a session opened in a new terminal window, which do not get the
  variable.
- **A `--config` file that asks for shielding**: a launch does not take its shield
  from that file.

The REST server answers `400` before it stores anything to a task or session whose
`secretShielding` asks for anything but `off`, and to a session it would place on
an executor or in a guest while the settings it knows have shielding on. An
execution profile that asks for shielding is not admitted. A retry that would
create its task under a stored contract that asks for shielding is answered `400`
as well. The executor looks at its own settings and those of the checkout before it
starts an agent.

## Content-coded request bodies

_Approved 2026-12-11 by ZK (content-coded request bodies)._

An agent may send a request body with a `Content-Encoding`
([RFC 9110 § 8.4](https://www.rfc-editor.org/rfc/rfc9110#section-8.4)). The
scan always reads the plaintext: an inference request body that declares a
coding is decoded before shielding, for every coding the proxy reads: `gzip`
(`x-gzip`), `deflate` (zlib-wrapped or raw), `br`, `zstd`
([RFC 8878 § 7.2](https://www.rfc-editor.org/rfc/rfc8878#section-7.2), with
at most an 8 MiB window), and a list of them, undone last to first.

- **Unchanged.** When shielding replaces nothing, the body is forwarded
  exactly as the agent sent it, with its own `Content-Encoding`.
- **Rewritten.** When shielding replaces a value, the shielded plaintext is
  forwarded uncoded: the request carries no `Content-Encoding` and declares the
  plaintext's length. No coding is re-applied, so one rule covers every coding
  and nothing can fail between the scan and the relay.
- **Undecodable.** While shielding is active (in `on` mode as in `strict`, and
  with department patterns), a body that declares a coding the proxy cannot
  decode is blocked and not relayed, with the same `SecretLeakBlocked` event
  and error response as any other blocked body: an unknown coding, a corrupt
  or truncated stream, or a body that decodes to more than the proxy's 16 MiB
  request-body bound (a decompression bomb; decoding stops one byte past the
  bound). `on` mode forwards an unparseable body because the backstop still
  read its bytes; a body in a coding the proxy cannot decode hides its content
  from the backstop too.

The capture reads request bodies through the same decoder whether or not
shielding is active ([LLM-Request-Capture](LLM-Request-Capture.md), step 4 of
the transparent interpose path).

## Security and audit

- The value↔placeholder map holds real secret values in proxy memory only; it is
  never logged and never written to disk.
- AHR recordings store the **shielded** (tokenized) form of requests/responses.
  The shielding
  detector is shared with the existing payload-redaction step described in
  [LLM-Request-Capture](LLM-Request-Capture.md) and
  [AHR-Event-Fusion](AHR-Event-Fusion.md).
- Every producer of a recording replaces the session's registered secret values
  before it writes, including a value split across two writes (☐ planned for
  terminal and command output, tool results, errors and attachments). If a
  producer can't read the registered values, it writes a gap marker instead of the
  bytes. Only registered values, in the form in which they were registered, are
  replaced. A value that nobody registered, or that a program printed in another
  form, such as Base64, stays in the recording. Recordings are therefore handled
  as secret material in all cases. _Design choice, 2026-12-23._
- Observability events (`SecretShielded`, `SecretLeakBlocked`,
  `SecretShieldDegraded`) MUST carry a **static, safe `secret_id`** — a signature ID
  (`pattern:aws_access_key_id`), an opaque salted hash, or a config-assigned opaque
  handle — a coarse `secret_class`, and a coarse `count_bucket` (`1` | `2-5` | `many`),
  **never the matched value and never the operator-chosen secret name or file path**. For
  an **undeclared** backstop hit there is no predefined name, so the id MUST be the
  signature/hash — populating it with the matched string would write the plaintext secret
  into the AHR record. Exact names, paths, and source labels appear **only** in an
  owner-local audit view (the tamper-evident security audit stream), never in site-facing
  streams or shared/exported AHR files. See
  [AHR-Event-Fusion → Outbound Secret Shielding Events](AHR-Event-Fusion.md#outbound-secret-shielding-events)
  and its [Security Audit Stream](AHR-Event-Fusion.md#security-audit-stream-tamper-evident-vs-ahr-observability).

## Capability model

Each recorded session reports shielding posture in its monitoring capability
summary as `secret_shielding`:

- `full` — shielding active; all configured known values loaded and the outbound
  scan ran on every request.
- `degraded` — `on` mode forwarded one or more bodies it could not fully scan, or
  the pattern backstop was disabled.
- `off` — shielding disabled, or monitoring disabled so the proxy is not in path.

Because shielding depends on the proxy being in the traffic path, a launch with
shielding on and `--no-monitoring` is refused (§ Launches that are refused).

For a **`third_party_no_store` session the effective posture MUST be `full`** (with
`strict` fail-closed scanning): `degraded` and `off` are rejected before launch as
part of the non-overridable third-party policy floor, because a degraded scan would
silently drop the security evidence the grant depends on. Any body that cannot be
fully scanned **blocks the request** with a typed error rather than forwarding it or
recording a `degraded` event. See
[AHR-Event-Fusion → Monitoring Modes and Capabilities](AHR-Event-Fusion.md#monitoring-modes-and-capabilities).

## Limitations

- **Transformed copies.** Plain exact-match would miss a secret that appears
  base64-encoded, URL-/JSON-escaped, or line-wrapped. As of M5, the request path
  is **encoding-aware** for known values: each known value also registers its
  base64 / base64url / URL-encoded / JSON-escaped / whitespace-collapsed / **hex
  (lower+upper)** variants as additional patterns mapping to a placeholder. Each
  encoding variant is tokenized to a **distinct, representation-tagged placeholder**
  that records its **provenance** — the (secret, encoding) pair it stood in for —
  rather than collapsing every representation onto one raw-value placeholder.
  Because the map is keyed by representation, rehydration (in the trusted class)
  restores each placeholder to the **original encoding form** the request carried:
  a base64 occurrence round-trips to the base64 form, a hex occurrence to hex, and a
  raw occurrence to the raw value, so a shielded config value is written back in the
  exact form the model emitted it, not silently re-decoded. A content-coded
  request body is decoded before the scan, and one the proxy cannot decode is
  blocked (§ Content-coded request bodies). The pattern backstop still covers
  undeclared secrets.
- **Placeholder mangling.** If the model does not echo a placeholder verbatim
  (reformats, splits, translates it), that instance cannot be restored. The
  placeholder format minimizes this; partial restoration is not attempted. As of
  M5 the response rehydrator is **map-driven** — it matches the generic
  `[AH_TKN_<hex>]` shape and counts every token-shaped fragment it cannot restore
  from the live map (`ShieldOutcome::unrestored_fragments`) so mangling is
  observable; in the streaming path each fragment is counted **exactly once**
  (deferred until it drains past the carry-tail cut, so a fragment retained across
  chunks is not double-counted). No surveyed tool publishes empirical
  mangling/streaming-fragmentation rates, so this is measured in-house.
- **Safety-filter refusals.** A token whose surrounding context still names the
  sensitive type can cause the model to refuse (observed at ~15–20% in one study);
  this is why the placeholder carries no sensitive label and why, if a secret is
  embedded in an obviously sensitive phrase, the phrase is neutralized alongside
  tokenization. The live safety-refusal-rate bake-off across candidate formats
  requires a real model and is therefore a **manual, out-of-CI** check (consistent
  with the repo's live-provider-tests-are-manual policy). A harness ships for it:
  `just test-shield-bakeoff` (an `#[ignore]`-by-default test that does real work
  only when `AH_SHIELD_BAKEOFF_MODEL_URL` is set), which compares the neutral
  `[AH_TKN_<hex>]` token against typed/labelled and Unicode-delimited candidates by
  refusal and unrestored-fragment rate. The already-validated neutral
  `[AH_TKN_<hex>]` format is the chosen production token.
- **Semantic dependence.** A task that genuinely requires the model to reason
  about a secret's _content_ (rare for coding agents, which pass secrets through
  to tools) will not work while that secret is shielded.

## Prior art on placeholder format

The reversible tokenize→detokenize pattern and its placeholder-format trade-offs
are established in LLM data-privacy tooling:

- **LLM Guard** (Protect AI) — Anonymize/Deanonymize scanners with a Vault that
  maps `[REDACTED_PERSON_1]`-style typed, numbered placeholders back to originals
  on the response. Confirms the vault-mapping + unique-numbered-token approach.
- **Microsoft Presidio** — default `<ENTITY_TYPE>` placeholders, but only the
  `encrypt` operator is reversible; plain replace/mask/redact are irreversible by
  design. Reinforces that generic type placeholders are not a reversibility
  mechanism on their own.
- **LiteLLM PII masking v2** (Presidio-backed) — `output_parse_pii` restores
  previously masked inputs on the response, but only un-masks prior inputs and
  cannot disambiguate colliding generic `<PERSON>` tokens — motivating
  unique-per-value tokens.
- **Empirical quality study (109 tests)** — deterministic unique tokens
  (`PERSON_a8k2`) preserved 91–96% of output quality vs 54–68% for generic masks,
  and tokens retaining a sensitive label triggered safety refusals in ~15–20% of
  tests ("context phrase neutralization"). This is the basis for the
  unique-but-neutral-label guidance above.
- **Format-preserving tokenization** (Skyflow-style) — tokens that look like a
  valid value of the same type keep the model maximally natural but require a vault
  lookup to reverse; an option for structured secrets, weighed in M5.

Sources: [LLM Guard Deanonymize](https://protectai.github.io/llm-guard/output_scanners/deanonymize/),
[LLM Guard Anonymize source](https://github.com/protectai/llm-guard/blob/main/llm_guard/input_scanners/anonymize.py),
[Presidio anonymizer](https://microsoft.github.io/presidio/anonymizer/),
[LiteLLM PII masking v2](https://docs.litellm.ai/docs/proxy/guardrails/pii_masking_v2),
[109-test quality study](https://dev.to/nopii_hq/we-ran-109-tests-to-measure-how-pii-protection-methods-affect-llm-output-quality-heres-what-we-1k2f).

## References

- [LLM-Request-Capture](LLM-Request-Capture.md) — TLS termination, per-provider
  request/response body parsing, and the payload-redaction step the shielding
  detector plugs into.
- [AHR-Event-Fusion](AHR-Event-Fusion.md) — observability events and the
  monitoring capability summary.
- [Configuration](Configuration.md) — the `[secret-shielding]` manifest.
- [CLI](CLI.md) — `--secret-shield` and related flags.
- [REST-Service/API](REST-Service/API.md) — `secretShielding` session parameters.
- [Credentials-Management](Credentials-Management.md) — the orthogonal credential
  brokering / runtime switching the proxy already performs.
- `crates/llm-api-proxy/src/mitm.rs` — MITM that would host the transform stage.

## Implementation

- [`crates/llm-api-proxy`](../crates/llm-api-proxy): Reversible secret tokenization proxy and streaming traffic scanner
- [`crates/ah-credentials`](../crates/ah-credentials): Local secret discovery, pattern detection, and credential isolation
- [`crates/ah-vault`](../crates/ah-vault): Encrypted credential and token persistence store
- [`crates/ah-active-proxy/src/shield`](../crates/ah-active-proxy/src/shield): Department pattern registry and trust-class-gated reversible tokenizer
- [`crates/llm-api-proxy/src/shielding_launch.rs`](../crates/llm-api-proxy/src/shielding_launch.rs): the session's shielding components from the launch flags, department patterns included

## Key Integration Tests

- [`crates/ah-cli/tests/shield_mode_refusal.rs`](../crates/ah-cli/tests/shield_mode_refusal.rs): every launch path of the real `ah` refuses `strict` from each place, shielding without the proxy, and the flags it would lose, and starts the agent without them
- [`crates/config-core/tests/unavailable_shield_mode.rs`](../crates/config-core/tests/unavailable_shield_mode.rs): `strict` in each configuration layer, also when another layer wins or pins the mode
- [`crates/ah-rest-server/tests/shield_refusal.rs`](../crates/ah-rest-server/tests/shield_refusal.rs): tasks, sessions and execution profiles that ask for shielding are refused before anything is stored
- [`crates/ah-credential-broker/src/escape.rs`](../crates/ah-credential-broker/src/escape.rs): `test_department_shield_patterns_tokenize_iban_ein_and_crm_pii` — department data is tokenized before the outbound LLM request (checked with the broker's multi-encoding leak oracle) and cleartext rehydration is refused for `third_party_no_store`
- [`crates/llm-api-proxy/tests/department_shield_live.rs`](../crates/llm-api-proxy/tests/department_shield_live.rs): `e2e_connector_tool_results_are_tokenized_before_the_provider_sees_them` and `department_and_secret_tokens_share_one_rehydrator` — the real proxy process tokenizes connector data before the provider sees it, and one rehydrator restores department and secret tokens in a trusted-local session only
- [`crates/llm-api-proxy/tests/department_shield_live.rs`](../crates/llm-api-proxy/tests/department_shield_live.rs): `department_patterns_fail_closed_on_an_unscannable_body` and `department_patterns_block_a_body_over_8_mib` — with department patterns active, a body the walk cannot scan, or one byte over the 8 MiB bound, is blocked, and a body exactly at the bound is forwarded tokenized
- [`crates/llm-api-proxy/tests/coded_request_bodies.rs`](../crates/llm-api-proxy/tests/coded_request_bodies.rs): content-coded request bodies through the MITM over HTTP/1.1 and HTTP/2 — a secret or a department pattern hit inside a `zstd`, `br`, `gzip`, `deflate` or stacked body reaches the provider tokenized and uncoded, an unchanged coded body is forwarded byte-identical, a body in an unknown coding, a corrupt stream or a decompression bomb is refused in `on` and `strict` without reaching the provider, and the capture records a `zstd` request decoded
- [`crates/llm-api-proxy/tests/capability_registry_fixtures.rs`](../crates/llm-api-proxy/tests/capability_registry_fixtures.rs): Outbound secret masking, tokenization, and reverse mapping fidelity
- [`crates/llm-api-proxy/tests/agent_request_fixtures.rs`](../crates/llm-api-proxy/tests/agent_request_fixtures.rs): Agent request streaming fixture tests with secret tokenization
- [`crates/ah-credentials/tests/storage_integration.rs`](../crates/ah-credentials/tests/storage_integration.rs): Integration tests for credential isolation and persistence
