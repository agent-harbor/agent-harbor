# Monitoring Transport Trust Injection and Transparent Proxy Feasibility

**Status (as of 2026-05-11):** research and architecture notes.  

## 1) Goal

The current monitoring approach in `AHR-Event-Fusion.md` uses a standard HTTP proxy path, which can disturb normal agent auth in some clients. This note records whether per-process TLS trust injection is feasible, and when a fully transparent interception path is realistic.

## 2) Per-process trust injection feasibility

We can inject env vars into each launched process through AH launchers (`recording_env_vars_for_agent` + command env override in the launcher layer). The question is whether each target agent/runtime reads those vars reliably for that path.

| Agent | Documented runtime behavior | Proxy vars observed | CA trust vars observed | Practical confidence |
|---|---|---|---|---|
| Claude Code | Node-based CLI with enterprise network configuration settings | `HTTP_PROXY`, `HTTPS_PROXY`, `NO_PROXY` documented for explicit proxying | `NODE_EXTRA_CA_CERTS`, `CLAUDE_CODE_CERT_STORE` (`bundled`/`system`) documented | High |
| GitHub Copilot CLI / Cloud Agent | Supports proxy mode in GitHub docs; docs mention custom certs | `HTTPS_PROXY` / `HTTP_PROXY` and variants in docs (and cloud-agent variables in runner flow) | `NODE_EXTRA_CA_CERTS` documented for custom certs | High |
| Gemini CLI | Official Gemini docs show proxy config examples for enterprise and settings for base URL overrides; no first-class proxy doc section in all pages | Environment variable use for proxy is indicated (enterprise docs; config/examples mention proxy env usage) | No explicit proxy CA var listed in the same sections; runtime is Node-based, so Node CA/ proxy vars apply when code path uses Node `fetch/http` | Medium |
| OpenAI Codex CLI | OpenAI docs confirm `OPENAI_API_KEY`, API sign-in flow, and config values driven by env; explicit proxy var list is not clearly documented publicly | Not explicitly documented in public docs as a first-class env var set; issues indicate inconsistent proxy behavior in some flows | `OPENAI_BASE_URL` observed in config examples and ecosystem docs; no universal proxy env list in official public snippets | Low/uncertain |
| Cursor CLI | Public docs are JS-heavy and do not expose a stable proxy variable reference in accessible docs pages; existing local spec shows `CURSOR_API_*` and `NODE_OPTIONS` as explicit env inputs | Not confirmed | Not confirmed | Low/uncertain |
| OpenCode | Docs list many env vars and MCP per-tool `env`, but no top-level client-wide proxy/CA variable section in discovered docs | Not confirmed | Not confirmed | Low/uncertain |
| Sourcegraph Cody (CLI) | CLI auth via env, endpoint and token | No CLI-level proxy env in docs; editor docs discuss proxy config in IDE settings | No CLI proxy CA var listed | Low/uncertain |
| Goose | Large env-var surface and provider overrides; no proxy section surfaced in the current docs slice | Not confirmed | Not confirmed | Low/uncertain |

### Key practical rule

For monitoring reliability, treat **explicit proxy + per-agent runtime allowances** as the baseline, and do not assume proxy variables are inherited unless a class docs page explicitly confirms it.

## 3) Why explicit proxy remains preferable

Transparent proxying adds platform-level complexity (routing/ownership, cert install, and loop prevention). Explicit proxying allows:
- deterministic routing controlled by process env
- per-agent scoping via launcher env injection
- easier rollback (remove proxy vars for one agent only)

This is already compatible with Node’s runtime model when enabled with `NODE_USE_ENV_PROXY=1`:
- `HTTP_PROXY`, `HTTPS_PROXY`, `NO_PROXY` are recognized when proxy mode is enabled
- `NODE_EXTRA_CA_CERTS` is available to add a custom CA in process scope
- per-node docs also note `SSL_CERT_FILE`/`SSL_CERT_DIR` paths can override OpenSSL trust for Node process TLS load paths

## 4) Transparent proxy research (mitmproxy path)

### 4.1 Mitmproxy transparent behavior

mitmproxy supports transparent mode on Linux and macOS with kernel routing redirection:
- Linux examples show `iptables`/`ip6tables` REDIRECT rules for ports 80/443
- macOS examples use `pf` `rdr pass` rules
- Traffic is routed at layer 3/4 to local mitmproxy without agent config changes

### 4.2 macOS caveats

mitmproxy’s own docs note that regular inbound redirect mode on macOS does **not** catch traffic emitted by the host running mitmproxy itself; external host placement or newer local-redirect mechanisms are required for same-machine interception.

They introduced macOS local redirect mode (`mitmproxy --mode local`) for process-targeted interception on the same machine.

### 4.3 Stability caveats

The transparent mode page explicitly recommends WireGuard/local-capture where possible (easier setup, and UDP support notes).

For transparent interception in our context:
- We still need to keep a proxy CA trusted by the spawned process
- Network stack rules are system/runtimes sensitive
- This can break tooling that assumes direct TCP behavior (connection pooling, mTLS expectations, pinning, auth-cookie flows)

## 5) Recommended implementation path

1. **Default path for all target agents:** explicit proxy mode only.
   - inject standard proxy env only for agents with documented support
   - inject process trust vars (`NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, `SSL_CERT_DIR`) for Node/OpenSSL-aware runtimes
2. **Fallback path (strictly optional):** transparent mode only where agent runtime has no stable proxy mode and only after local validation matrix passes (Linux/macos + target agent).
3. **Per-agent policy:** keep an explicit allowlist in launcher config:
   - `proxy_capable = true` only when docs or tested behavior confirms
   - `trust_injection_mode = [none|node|openssl|both]`
4. **Rollout gating:**
   - no global `curl` / system cert mutation
   - only process-scoped env injection
   - keep event IDs to show whether a request path used explicit proxy vs direct/transparent

## 6) Open questions for next pass

- Should we add runtime probes that assert which proxy-related env vars are present in each target at process start and record them in AH events?
- Do we want to block transparent-mode fallback by default and only enable for pre-approved command classes?
- Can we confirm Codex/Cursor/OpenCode proxy behavior from maintainer docs or local source in one targeted follow-up pass?

## 7) Source references used for this draft

- [Claude Code enterprise network configuration](https://docs.anthropic.com/en/docs/claude-code/corporate-proxy)
- [GitHub Copilot network settings](https://docs.github.com/en/copilot/concepts/network-settings)
- [OpenAI Codex CLI docs](https://www.mintlify.com/openai/codex/configuration/overview) and [OpenAI Codex login docs](https://www.mintlify.com/openai/codex/cli/login)
- [Gemini CLI enterprise docs (proxy/base URL and config)](https://github.com/google-gemini/gemini-cli/blob/main/docs/cli/enterprise.md)
- [Gemini CLI configuration variables](https://github.com/google-gemini/gemini-cli/blob/main/docs/reference/configuration.md)
- [OpenCode CLI environment variable section](https://github.com/anomalyco/opencode/blob/dev/packages/web/src/content/docs/cli.mdx)
- [Sourcegraph Cody environment variables](https://sourcegraph.com/docs/cli/explanations/env)
- [Sourcegraph Cody proxy setup guidance](https://sourcegraph.com/docs/cody/capabilities/proxy-setup)
- [Node.js CLI flags and env vars (`NODE_EXTRA_CA_CERTS`, `NODE_USE_ENV_PROXY`, proxy vars)](https://nodejs.org/download/release/v22.18.0/docs/api/cli.html)
- [Node.js HTTP proxy support docs](https://nodejs.org/learn/http/enterprise-network-configuration)
- [mitmproxy transparent how-to docs](https://docs.mitmproxy.org/stable/howto/transparent/)
- [mitmproxy proxy modes and caveats](https://docs.mitmproxy.org/stable/concepts/modes/)
- [curl CA cert env vars](https://curl.se/docs/manpage.html)
- [HTTPX environment variable behavior](https://www.python-httpx.org/environment_variables/)
