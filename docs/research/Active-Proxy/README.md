# Active Proxy Provider Evidence

<!-- cspell:words unreviewed -->

This directory holds the non-normative evidence used to develop the public
Active Proxy specification. Findings are isolated by provider because cache
semantics, API surfaces, usage fields, client request construction, and
continuation modes are not portable.

The normative, standalone design is
[Active Proxy](../../../specs/Active-Proxy.md). Public specifications do not link
back to these research files.

## Current dossiers

| Provider                          | Evidence level                                       | What is established                                                                              | Next gate                                                       |
| --------------------------------- | ---------------------------------------------------- | ------------------------------------------------------------------------------------------------ | --------------------------------------------------------------- |
| [OpenAI](OpenAI.md)               | `docs_only`; unreviewed operator fork observation    | Operator-observed sibling reuse awaits reproducible M13 artifacts                                | Reproduce, then test public API billing and streamed correction |
| [Anthropic](Anthropic.md)         | `docs_only`; unreviewed operator sibling observation | Operator-observed A → B → A retention awaits reproducible M13 artifacts                          | Reproduce, then run native MITM response-only mutation          |
| [Google Gemini](Google-Gemini.md) | `docs_only`; live inference `access_blocked`         | Implicit caching and accounting documented; CLI stopped locally before inference                 | Provision one named Google authentication surface               |
| [xAI](xAI.md)                     | `docs_only`; live inference `access_blocked`         | Exact-prefix and sticky-routing contract documented; Grok CLI reported that it was not signed in | Provision one named xAI authentication surface                  |

Use [Provider Evidence Template](Provider-Evidence-Template.md) for each new API
surface. Amazon Bedrock, Azure OpenAI, Azure AI Foundry, Google Vertex AI, and
other hosted variants require separate dossiers when their caching or
continuation behavior differs from the first-party API.

Cross-agent hook composition and native-hook overlap are tracked separately in
[Agent Hook Composition Evidence](Agent-Hook-Composition.md).

## 2026-08-24 access inventory

| Surface                                | Authenticated inference available | Empirical outcome                                               |
| -------------------------------------- | --------------------------------- | --------------------------------------------------------------- |
| ChatGPT Codex subscription backend     | Yes                               | Unreviewed operator fork/accounting observation; M13 pending    |
| Claude Code subscription backend       | Yes                               | Unreviewed operator sibling/accounting observation; M13 pending |
| OpenAI public API                      | No API key                        | Not run                                                         |
| Anthropic public API                   | No API key                        | Not run                                                         |
| Gemini CLI / Developer API / Vertex AI | No configured auth                | CLI stopped locally with auth error before inference            |
| Grok Build / xAI public API            | No configured auth                | CLI stopped locally with not-signed-in error before inference   |
| Azure OpenAI / Microsoft Foundry       | No credential                     | Not run                                                         |
| Amazon Bedrock                         | No AWS credential                 | Not run                                                         |
| Google Vertex AI                       | No ADC or service-account context | Not run independently from the Gemini CLI bootstrap probe       |
| OpenRouter                             | No API key                        | Not run; routing-layer results cannot qualify upstream caching  |

`access_blocked` is not a cache result. It means the request did not reach model
inference and therefore yielded no provider cache accounting.

## Evidence rules

- Label documentation, source inspection, MITM observation, and controlled
  experiments separately.
- Scope every conclusion to provider, endpoint family, model, client, transport,
  continuation mode, authentication mode when relevant, date, and region when
  known.
- Use provider-reported token accounting. Latency alone is not proof of a cache
  hit.
- Treat undocumented internal mechanisms as unknown even when external behavior
  is repeatable.
- Never commit authorization headers, cookies, account identifiers, raw cache
  keys, secrets, or private prompts.
- Delete raw credential-bearing captures after producing sanitized derived
  evidence and fixtures.
- Preserve contradictory primary documentation and use the conservative
  interpretation until experiments resolve it.
