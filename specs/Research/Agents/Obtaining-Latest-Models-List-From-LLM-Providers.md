# Obtaining Latest Models List From LLM Providers

This document describes the APIs available for dynamically obtaining the list of available models from major LLM providers.

## Overview

Each LLM provider offers an API endpoint to list available models. These endpoints typically require authentication via API keys and return model metadata including identifiers, names, and capabilities.

## Provider APIs

### Anthropic

**Endpoint:** `GET https://api.anthropic.com/v1/models`

**Authentication:**

- Header: `x-api-key: <ANTHROPIC_API_KEY>`
- Header: `anthropic-version: 2023-06-01` (required)

**Environment Variable:** `ANTHROPIC_API_KEY`

**Response Format:**

```json
{
  "data": [
    {
      "id": "claude-sonnet-4-20250514",
      "type": "model",
      "display_name": "Claude Sonnet 4",
      "created_at": "2025-05-14T00:00:00Z"
    }
  ],
  "has_more": false,
  "first_id": "claude-sonnet-4-20250514",
  "last_id": "claude-3-haiku-20240307"
}
```

**Documentation:** <https://docs.anthropic.com/en/api/models-list>

---

### OpenAI

**Endpoint:** `GET https://api.openai.com/v1/models`

**Authentication:**

- Header: `Authorization: Bearer <OPENAI_API_KEY>`

**Environment Variable:** `OPENAI_API_KEY`

**Response Format:**

```json
{
  "object": "list",
  "data": [
    {
      "id": "gpt-4o",
      "object": "model",
      "created": 1715367049,
      "owned_by": "system"
    },
    {
      "id": "gpt-4-turbo",
      "object": "model",
      "created": 1712361441,
      "owned_by": "system"
    }
  ]
}
```

**Documentation:** <https://platform.openai.com/docs/api-reference/models/list>

---

### Google (Gemini)

**Endpoint:** `GET https://generativelanguage.googleapis.com/v1beta/models`

**Authentication:**

- Query parameter: `?key=<GOOGLE_API_KEY>`
- Or Header: `Authorization: Bearer <OAUTH_TOKEN>` (for OAuth)

**Environment Variable:** `GOOGLE_API_KEY` or `GEMINI_API_KEY`

**Response Format:**

```json
{
  "models": [
    {
      "name": "models/gemini-2.0-flash",
      "version": "2.0",
      "displayName": "Gemini 2.0 Flash",
      "description": "Fast and versatile multimodal model",
      "inputTokenLimit": 1048576,
      "outputTokenLimit": 8192,
      "supportedGenerationMethods": ["generateContent", "countTokens"]
    }
  ]
}
```

**Documentation:** <https://ai.google.dev/api/models#method:-models.list>

---

### Azure OpenAI

**Endpoint:** `GET https://<resource-name>.openai.azure.com/openai/models?api-version=2024-02-01`

**Authentication:**

- Header: `api-key: <AZURE_OPENAI_API_KEY>`

**Environment Variables:**

- `AZURE_OPENAI_API_KEY`
- `AZURE_OPENAI_ENDPOINT` (the resource URL)

**Response Format:**

```json
{
  "data": [
    {
      "id": "gpt-4o",
      "object": "model",
      "created": 1715367049,
      "owned_by": "system"
    }
  ]
}
```

**Note:** Azure OpenAI requires a deployed model instance. The models endpoint lists models available for deployment, not necessarily deployed models.

**Documentation:** <https://learn.microsoft.com/en-us/azure/ai-services/openai/reference#models>

---

### AWS Bedrock

**Endpoint:** `GET https://bedrock.<region>.amazonaws.com/foundation-models`

**Authentication:**

- AWS Signature Version 4 (SigV4)
- Requires IAM credentials with `bedrock:ListFoundationModels` permission

**Environment Variables:**

- `AWS_ACCESS_KEY_ID`
- `AWS_SECRET_ACCESS_KEY`
- `AWS_REGION` (e.g., `us-east-1`)

**Response Format:**

```json
{
  "modelSummaries": [
    {
      "modelArn": "arn:aws:bedrock:us-east-1::foundation-model/anthropic.claude-3-sonnet-20240229-v1:0",
      "modelId": "anthropic.claude-3-sonnet-20240229-v1:0",
      "modelName": "Claude 3 Sonnet",
      "providerName": "Anthropic",
      "inputModalities": ["TEXT", "IMAGE"],
      "outputModalities": ["TEXT"],
      "customizationsSupported": [],
      "inferenceTypesSupported": ["ON_DEMAND"]
    }
  ]
}
```

**Documentation:** <https://docs.aws.amazon.com/bedrock/latest/APIReference/API_ListFoundationModels.html>

---

### Ollama (Local)

**Endpoint:** `GET http://localhost:11434/api/tags`

**Authentication:** None required (local service)

**Environment Variable:** `OLLAMA_HOST` (optional, defaults to `http://localhost:11434`)

**Response Format:**

```json
{
  "models": [
    {
      "name": "llama3.2:latest",
      "model": "llama3.2:latest",
      "modified_at": "2024-11-15T10:30:00Z",
      "size": 2019393189,
      "digest": "a80c4f17acd55265...",
      "details": {
        "parent_model": "",
        "format": "gguf",
        "family": "llama",
        "families": ["llama"],
        "parameter_size": "3.2B",
        "quantization_level": "Q4_K_M"
      }
    }
  ]
}
```

**Documentation:** <https://github.com/ollama/ollama/blob/main/docs/api.md#list-local-models>

---

### OpenRouter

**Endpoint:** `GET https://openrouter.ai/api/v1/models`

**Authentication:**

- Header: `Authorization: Bearer <OPENROUTER_API_KEY>`

**Environment Variable:** `OPENROUTER_API_KEY`

**Response Format:**

```json
{
  "data": [
    {
      "id": "anthropic/claude-3.5-sonnet",
      "name": "Claude 3.5 Sonnet",
      "description": "Anthropic's most intelligent model",
      "context_length": 200000,
      "pricing": {
        "prompt": "0.000003",
        "completion": "0.000015"
      },
      "top_provider": {
        "max_completion_tokens": 8192
      },
      "per_request_limits": null
    }
  ]
}
```

**Documentation:** <https://openrouter.ai/docs/models>

---

### LiteLLM Proxy

**Endpoint:** `GET http://<litellm-host>/model/info`

**Authentication:**

- Header: `Authorization: Bearer <LITELLM_API_KEY>` (if configured)

**Environment Variables:**

- `LITELLM_API_KEY` (optional)
- `LITELLM_BASE_URL`

**Response Format:**

```json
{
  "data": [
    {
      "model_name": "gpt-4",
      "litellm_params": {
        "model": "azure/gpt-4"
      },
      "model_info": {
        "max_tokens": 8192,
        "input_cost_per_token": 0.00003,
        "output_cost_per_token": 0.00006
      }
    }
  ]
}
```

**Documentation:** <https://docs.litellm.ai/>

---

## Summary Table

| Provider      | Endpoint             | Auth Header             | Environment Variable                         |
| ------------- | -------------------- | ----------------------- | -------------------------------------------- |
| Anthropic     | `/v1/models`         | `x-api-key`             | `ANTHROPIC_API_KEY`                          |
| OpenAI        | `/v1/models`         | `Authorization: Bearer` | `OPENAI_API_KEY`                             |
| Google Gemini | `/v1beta/models`     | Query param or Bearer   | `GOOGLE_API_KEY`                             |
| Azure OpenAI  | `/openai/models`     | `api-key`               | `AZURE_OPENAI_API_KEY`                       |
| AWS Bedrock   | `/foundation-models` | AWS SigV4               | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` |
| Ollama        | `/api/tags`          | None                    | `OLLAMA_HOST`                                |
| OpenRouter    | `/api/v1/models`     | `Authorization: Bearer` | `OPENROUTER_API_KEY`                         |
| LiteLLM       | `/model/info`        | `Authorization: Bearer` | `LITELLM_API_KEY`                            |

## Implementation Considerations

### Credential Management

To dynamically fetch models, the application needs access to the provider's API credentials. These are typically the same credentials used by the AI coding agents themselves. Options include:

1. **Environment variables**: Read from the same env vars the agents use
2. **Credential stores**: macOS Keychain, Windows Credential Manager, Linux Secret Service
3. **Configuration files**: Provider-specific config files (e.g., `~/.anthropic/credentials`)

### Caching Strategy

Model lists don't change frequently, so a caching strategy is recommended:

1. **Stale-while-revalidate**: Return cached data immediately, refresh in background
2. **TTL-based cache**: Refresh every 24 hours or on user request
3. **Fallback to static list**: If API fails, use baked-in defaults

### Rate Limiting

Most providers have rate limits on their APIs. The models endpoint is typically low-rate, but implementations should:

1. Cache aggressively
2. Implement exponential backoff on failures
3. Share results across sessions/processes where possible

## Account-Based (OAuth) Authentication

Some AI coding agents support account-based authentication via OAuth, where users log in with their provider account instead of managing API keys. This section describes how to reuse these credentials for model discovery.

### Claude Code (Anthropic Console OAuth)

Claude Code supports OAuth authentication via the Anthropic Console. When users run `claude login`, they authenticate through a browser flow and credentials are stored locally.

**Credential Storage:**

- **macOS**: Keychain under service name `Claude Code-credentials`
- **Linux**: `~/.claude/.credentials.json` or `~/.config/claude/.credentials.json`
- **Windows**: Windows Credential Manager

**Credential Format:**

```json
{
  "claudeAiOauth": {
    "accessToken": "sk-ant-...",
    "refreshToken": "...",
    "expiresAt": "2025-01-15T10:30:00Z"
  }
}
```

**Using OAuth Token for Model Discovery:**
The access token from Claude Code OAuth can be used with the Anthropic API's models endpoint:

```
GET https://api.anthropic.com/v1/models
Authorization: Bearer <access_token>
anthropic-version: 2023-06-01
```

**Implementation in ah-agents:** See `crates/ah-agents/src/claude.rs` - the `retrieve_credentials()` method handles extracting tokens from platform-specific stores.

---

### GitHub Copilot (GitHub Device Flow)

GitHub Copilot uses GitHub's OAuth Device Flow for authentication. Users authenticate via a code displayed in the terminal.

**Authentication Flow:**

1. Request device code: `POST https://github.com/login/device/code`
   - `client_id`: `Iv1.b507a08c87ecfe98` (GitHub Copilot's client ID)
   - `scope`: `read:user`
2. User visits `https://github.com/login/device` and enters the code
3. Poll for access token: `POST https://github.com/login/oauth/access_token`

**Credential Storage:**

- Goose stores tokens in `~/.config/goose/githubcopilot/info.json`
- The token is exchanged for a Copilot-specific API token via: `GET https://api.github.com/copilot_internal/v2/token`

**Using Token for Model Discovery:**

```
GET <copilot_api_endpoint>/models
Authorization: Bearer <copilot_token>
Copilot-Integration-Id: vscode-chat
```

---

### Cursor (Account Login)

Cursor stores authentication in a SQLite database within its configuration directory.

**Credential Storage:**

- **macOS**: `~/Library/Application Support/Cursor/User/globalStorage/state.vscdb`
- **Linux**: `~/.config/Cursor/User/globalStorage/state.vscdb`
- **Windows**: `%APPDATA%/Cursor/User/globalStorage/state.vscdb`

The database contains `cursorAuth/...` keys with authentication tokens.

**Implementation in ah-agents:** See `crates/ah-agents/src/cursor.rs` - the `cursor_auth_data_for_home()` method extracts tokens from the SQLite database.

---

### Databricks (OIDC OAuth)

Goose implements full OAuth 2.0 with PKCE for Databricks workspaces.

**Authentication Flow:**

1. Discover OIDC endpoints: `GET https://<workspace>/oidc/.well-known/oauth-authorization-server`
2. Start authorization flow with PKCE code challenge
3. User authorizes in browser
4. Exchange code for token at token endpoint

**Credential Storage:**

- Tokens cached in `~/.config/goose/databricks/oauth/<hash>.json`
- Includes access token, refresh token, and expiration

---

## Using Account Credentials for Model Discovery

### Feasibility Assessment

| Agent          | Can Use Account Creds for Models API? | Notes                                                     |
| -------------- | ------------------------------------- | --------------------------------------------------------- |
| Claude Code    | ✅ Yes                                | OAuth access token works with `/v1/models`                |
| GitHub Copilot | ✅ Yes                                | After token exchange, `/models` endpoint available        |
| Cursor         | ⚠️ Partial                            | Tokens are session-based, may not work with standard APIs |
| Gemini CLI     | ⚠️ Depends                            | Uses `gcloud auth` or API key; ADC tokens may work        |

### Recommended Approach

1. **Prefer ACP probing** when available (claude-code-acp, codex-acp)
2. **Fall back to stored credentials** for direct API calls:
   - Check platform-specific credential stores
   - Use refresh tokens to get fresh access tokens
   - Cache results with appropriate TTL
3. **Final fallback** to static catalog when no credentials available

### Security Considerations

- Never log or expose access/refresh tokens
- Respect token expiration and refresh appropriately
- Store extracted credentials in memory only, don't persist to disk
- Use platform credential stores (Keychain, Credential Manager) when available

## Related Work

- ACP (Agent Client Protocol) provides a standardized way for ACP-enabled agents to report their available models via the `session/new` response's `models.availableModels` field
- For agents with ACP support (via wrappers like `claude-code-acp`, `codex-acp`), prefer ACP probing over direct API calls
- The `ah-agents` crate (`crates/ah-agents/src/`) contains implementations for extracting credentials from various agents
