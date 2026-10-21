---
title: Agent Subscription-Backed Headless Credentials — Per-Agent Catalog
status: Draft
last_updated: 2026-09-09
---

# Agent Subscription-Backed Headless Credentials — Per-Agent Catalog

Part of the D1 discovery data for [Credential-Automation.md](Credential-Automation.md). It catalogs,
per coding-agent subscription, whether the vendor offers a **reusable long-lived credential** that
Agent Harbor can mint/import once and then use headlessly across the executor fleet — the pattern
`claude setup-token` established. Where such a credential exists, AH's job collapses to the easy
"long-lived issued token" path (mint once via one interactive login, store as a **shareable** vault
object, re-mint on expiry); where it does not, the account falls to the hard rotating-OAuth
machinery (per-executor lineage + repeated login-flow recovery).

**This is a cross-cutting _view_, not a source of truth.** The canonical, comprehensive home for
each agent (native credential files, auth modes, onboarding, session format, headless token) is its
per-agent doc at `specs/3rd-Party-Agents/<Agent>.md` §Credentials (per the
`3rd-Party-Agent-Description-Template.md`). This catalog exists to answer one cross-agent question —
_does the vendor offer a reusable subscription-backed headless credential, and how does AH treat
it?_ — by indexing into those per-agent sections, alongside the sibling summary
`3rd-Party-Agents/Cloud-Coding-Agents-Summary.md`. Keep per-agent facts in the per-agent doc; keep
only the comparison here.

The initial landscape survey was contributed by external research (2026-09-09); rows marked
**[AH-verified]** were independently confirmed against vendor docs on 2026-09-09 (see Verification
log). Others are **[unverified]** and are live-suite / follow-up targets. Not all agents are
supported by AH today; the catalog is intentionally broader than current support because AH plans to
add all of them, and this file is the place per-agent data accretes.

## Definition

A **subscription-backed headless credential** is a vendor-supported reusable secret that: (1) can be
placed on a remote machine / CI runner, (2) avoids interactive browser login on that machine after a
one-time setup, and (3) consumes the coding-agent **subscription** entitlement — _not_ a separately
billed model API key (BYOK). BYOK/provider-API keys (Aider, generic OpenCode provider keys) are
excluded: they are the trivial static-key case already handled by the vault, but they are not the
_subscription_ economics this catalog tracks.

## AH-support legend

- **Supported** today (native credential handling): Codex, Claude, Cursor, Gemini, Grok; Goose and
  OpenCode as harnesses. See [Credentials-Management.md](Credentials-Management.md).
- **Planned**: Copilot, Warp/Oz, Kiro, Amp, ClinePass, Augment, Antigravity, Devin, Junie, Windsurf,
  Replit — not yet supported; captured here for the roadmap.

## Master matrix

| Agent                                  | AH status | Headless credential                                                                                      | Subscription-backed?                                 | Documented lifetime                                       | AH strategy                                                                                  | Confidence                                                                                                      |
| -------------------------------------- | --------- | -------------------------------------------------------------------------------------------------------- | ---------------------------------------------------- | --------------------------------------------------------- | -------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- |
| **Claude Code**                        | Supported | `CLAUDE_CODE_OAUTH_TOKEN` via `claude setup-token`                                                       | ✅ (Pro/Max/Team/Ent)                                | **1 year**                                                | Easy — mint-once, shareable long-lived                                                       | **[AH-verified]**                                                                                               |
| **Codex (Business/Enterprise)**        | Supported | `CODEX_ACCESS_TOKEN` / `codex login --with-access-token` (admin-console)                                 | ✅ (workspace entitlement)                           | Finite, workspace-controlled (~7/30/60/90d) + revocable   | Easy-ish — shareable but re-mint on the short cycle                                          | **[AH-verified]**                                                                                               |
| **Codex (consumer: Plus/Pro/Free/Go)** | Supported | none — cached OAuth/refresh only                                                                         | ✅ but not portable                                  | rotating                                                  | **Hard** — rotating OAuth + reuse-detection; per-executor lineage                            | **[AH-verified]** (reuse-detection from source, D1)                                                             |
| **Cursor**                             | Supported | `CURSOR_API_KEY` (service-account/user); recommended for CI                                              | ✅ shared usage pool (same as IDE/Cloud)             | not publicly fixed                                        | Easy — shareable long-lived key                                                              | **[AH-verified]**                                                                                               |
| **Gemini / Antigravity**               | Supported | cached interactive Google OAuth login (Antigravity, Gemini CLI)                                          | ✅ portable OAuth login (non-rotating refresh token) | until revoked or unused for 6 months                      | Sign-in is escalation-first (DBSC on the browser session); the login then syncs as shareable | **[AH-verified]** (DBSC, D2); [Google docs](https://developers.google.com/identity/protocols/oauth2#expiration) |
| **Grok**                               | Supported | `XAI_API_KEY` (API) or OAuth session                                                                     | API key ✅ static                                    | n/a                                                       | API key = easy; OAuth session = per-executor                                                 | [unverified] (CLI identity — D1 caveat)                                                                         |
| **GitHub Copilot CLI**                 | Planned   | fine-grained user PAT w/ `Copilot Requests` (`COPILOT_GITHUB_TOKEN`); built-in `GITHUB_TOKEN` in Actions | ✅ (Copilot plan)                                    | **up to 1 year or non-expiring** (org policy may shorten) | Easy — mint-once, shareable; longest-lived option                                            | **[AH-verified]**                                                                                               |
| **Warp / Oz**                          | Planned   | Warp API key                                                                                             | ✅ personal keys use base credits                    | **1d / 30d / 90d / never**                                | Easy — shareable; "never" is best-in-class                                                   | [unverified]                                                                                                    |
| **Kiro CLI**                           | Planned   | `KIRO_API_KEY`                                                                                           | ✅ deducted from subscription credits                | not publicly fixed                                        | Easy — purpose-built subscription CI key                                                     | [unverified]                                                                                                    |
| **Amp**                                | Planned   | `AMP_API_KEY` access token (rejects short session token)                                                 | ✅ (Megawatt/Gigawatt)                               | not publicly fixed                                        | Easy — long-lived automation token                                                           | [unverified]                                                                                                    |
| **ClinePass**                          | Planned   | Cline API key                                                                                            | ✅ flat subscription quota                           | not publicly fixed                                        | Easy — shareable                                                                             | [unverified]                                                                                                    |
| **Augment / Auggie**                   | Planned   | `AUGMENT_SESSION_AUTH` (exported session JSON); service accounts                                         | ✅                                                   | not publicly fixed                                        | Easy-ish — exported session, less purpose-built                                              | [unverified]                                                                                                    |
| **Devin**                              | Planned   | service-user API key (org); personal PAT limited/beta                                                    | ⚠️ depends on arrangement                            | unclear                                                   | Depends                                                                                      | [unverified]                                                                                                    |
| **JetBrains Junie**                    | Planned   | `JUNIE_API_KEY` (headless)                                                                               | ❌ static key = separate usage billing               | —                                                         | **Not subscription-equivalent** — key doesn't draw the subscription                          | [unverified]                                                                                                    |
| **Windsurf**                           | Planned   | editor auth token                                                                                        | ❓ no documented subscription-backed headless token  | —                                                         | Unknown                                                                                      | [unverified]                                                                                                    |
| **Replit Agent**                       | Planned   | none documented                                                                                          | —                                                    | —                                                         | Unknown                                                                                      | [unverified]                                                                                                    |

## AH implications

1. **The long-lived-token path is the norm, not the Claude exception.** Milestones M1/M2's
   "mint/import a subscription-backed long-lived credential, store as shareable" capability applies
   to Claude, Copilot, Cursor, Warp, Kiro, Amp, ClinePass, Augment, and Codex Business/Enterprise.
   These accounts largely bypass the hard machinery.
2. **The hard rotating-OAuth work narrows to a short list**: **consumer Codex** (Plus/Pro/Free/Go —
   no portable token, proven reuse-detection). **Gemini/Antigravity** is hard only at sign-in (DBSC
   on the browser session → escalation-first, headed login); its Google OAuth refresh token does
   not rotate
   ([Google: Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)),
   so the resulting login syncs as a shareable credential. The per-executor-lineage +
   repeated-login-recovery + 2FA-in-the-loop investment must concentrate on rotating logins.
3. **Lifetime varies and drives re-mint cadence**: Claude 1yr; Copilot up-to-1yr/none; Warp
   configurable incl. never; Codex Biz/Ent short (~7–90d) → the scheduler must track per-credential
   `expires_at` and re-mint proactively for the short-cycle ones.
4. **Junie is a trap**: it has a headless static key but it moves you to separate usage billing, so
   it is _not_ a subscription-backed credential in this catalog's sense — treat as BYOK.

## Verification log (2026-09-09)

- **Codex access token** — confirmed Business/Enterprise-only, admin-console issued, finite expiry +
  revocable, `CODEX_ACCESS_TOKEN` / `codex login --with-access-token`
  ([developers.openai.com/codex/enterprise/access-tokens](https://developers.openai.com/codex/enterprise/access-tokens)).
- **Cursor** — confirmed `CURSOR_API_KEY` is the recommended CI auth and SDK/CLI draw on the shared
  subscription usage pool (same request pools as IDE/Cloud), not a separate seat
  ([cursor.com/docs/sdk/python](https://cursor.com/docs/sdk/python),
  [service-accounts](https://cursor.com/docs/account/enterprise/service-accounts)).
- **Copilot** — confirmed user-owned fine-grained PAT + `Copilot Requests` permission,
  `COPILOT_GITHUB_TOKEN`; built-in `GITHUB_TOKEN` usable in Actions since 2026-07
  ([docs.github.com](https://docs.github.com/en/copilot/how-tos/copilot-cli/set-up-copilot-cli/authenticate-copilot-cli),
  [changelog](https://github.blog/changelog/2026-07-02-copilot-cli-no-longer-needs-a-personal-access-token-in-github-actions/)).
- **Claude** — confirmed earlier: `setup-token` 1-year, Pro/Max/Team/Enterprise, model-requests-only
  ([code.claude.com/docs/en/authentication](https://code.claude.com/docs/en/authentication)).

Unverified rows (Warp/Kiro/Amp/ClinePass/Augment/Devin/Junie/Windsurf/Replit) carry the external
research's cited sources; confirm before building each adapter.

## Generated-view convention (spike)

To keep this catalog from drifting against the per-agent docs, each per-agent
`3rd-Party-Agents/<Agent>.md §Credentials` may carry a machine-readable `# ah:credentials` YAML block
(defined in `3rd-Party-Agent-Description-Template.md`; worked example in `Claude-Code.md`). The
matrix above can then be **generated** from those blocks rather than hand-maintained — adding an
agent is a new block, adding a column is a new field. This is the trait/typeclass-style resolution to
the per-agent-vs-per-aspect tension. The generator is not yet built; until it is, the matrix is
curated by hand and the per-agent block is the source of truth for its row.

## Related specs

[Credential-Automation.md](Credential-Automation.md) ·
[Credential-Automation-Discovery.md](Credential-Automation-Discovery.md) ·
[Credentials-Management.md](Credentials-Management.md) ·
[`Credential-Automation.milestones.org`](../milestones/Credential-Automation.milestones.org).
