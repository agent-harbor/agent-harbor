---
title: Outbound Secret Shielding
status: Draft
last_updated: 2026-06-24
---

<!-- cspell:words aidlp Skyflow Protecto bijective Corasick Deanonymize unscannable rehydrator bakeoff undecompressible -->

# Outbound Secret Shielding

## Overview

Outbound Secret Shielding keeps **local, project-specific secrets** — API keys,
passwords, private keys, connection strings — from reaching the third-party LLM
provider, while keeping the agent fully functional. The Agent Harbor MITM proxy
**reversibly tokenizes** secret values in LLM traffic: it replaces a real secret
with a stable placeholder on the request to the provider, and restores the real
value on the response coming back to the agent.

```
agent ──request: prompt contains REAL secret──▶ PROXY ──secret → placeholder──▶ LLM provider
agent ◀──restored: placeholder → REAL secret──  PROXY ◀──response w/ placeholder── LLM provider
```

The provider only ever sees placeholders, so a leaked prompt log or a future
training run never contains the user's secrets. The agent keeps working with real
values because the proxy **rehydrates** placeholders on the response path — when
the model emits a tool call such as "write this key to `config.yaml`," the agent
receives and writes the _real_ secret, not a redaction marker.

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

- **Protected against:** disclosure of local secrets to the LLM provider and its
  downstream storage/training. The adversary of interest is _inadvertent
  inclusion_ of secrets in prompts/tool-results, not a malicious agent (a
  malicious agent with egress is a separate concern handled by sandbox egress
  controls).
- **Trust boundary:** the proxy already terminates TLS and sees plaintext LLM
  traffic; it is the same trust boundary that already parses requests for token
  usage and tool-use. The value↔placeholder map lives only in proxy memory for
  the session.
- **Out of scope:** secrets the agent sends to non-LLM endpoints (covered by
  sandbox egress policy), and secrets the model is explicitly asked to _generate_.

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

## Security and audit

- The value↔placeholder map holds real secret values in proxy memory only; it is
  never logged and never written to disk.
- AHR recordings store the **shielded** (tokenized) form of requests/responses;
  the real secret value is never persisted to an AHR record. The shielding
  detector is shared with the existing payload-redaction step described in
  [LLM-Request-Capture](LLM-Request-Capture.md) and
  [AHR-Event-Fusion](AHR-Event-Fusion.md).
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

Because shielding depends on the proxy being in the traffic path, `strict` mode is
incompatible with `--no-monitoring`; launchers reject that combination rather than
silently forwarding secrets.

## Limitations

- **Transformed copies.** Plain exact-match would miss a secret that appears
  base64-encoded, URL-/JSON-escaped, or line-wrapped. As of M5, the request path
  is **encoding-aware** for known values: each known value also registers its
  base64 / base64url / URL-encoded / JSON-escaped / whitespace-collapsed / **hex
  (lower+upper)** variants as additional patterns mapping to the SAME placeholder,
  so an encoded copy is tokenized and round-trips to the raw value. In addition,
  an outbound request body carrying `Content-Encoding: gzip`/`deflate` is
  **decompressed, scanned/tokenized, and re-compressed** before relay (in `strict`
  mode an undecompressible body fails closed). The pattern backstop still covers
  undeclared secrets. Truly arbitrary, nested, or custom codecs cannot be
  exhaustively decoded and remain backstop-only.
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
