<!-- SPDX-License-Identifier: Apache-2.0 -->

# Extras — User-Defined Agent Capability Bundles

> **Status:** Design draft, 2026-07-13. Plans an unbuilt feature; the
> implementation plan is [Extras.milestones.org](./Extras.milestones.org).
> "Extra" is deliberately distinct from the
> [Agent-Capability-Model](./Agent-Capability-Model.md) (which describes
> what an agent _can do_); an Extra is what a _user adds_ to an agent.

## Summary

An **Extra** is a named, versioned bundle that a user defines once and
reuses across machines, workspaces, and agents. A single Extra can carry
any of: **skill files**, **MCP servers**, **plugins/extensions**, and the
**credentials** those pieces require. Agent Harbor translates one
source-format-neutral Extra into each coding agent's _native_ format at
launch — a Claude Code `SKILL.md` + `.mcp.json` entry, a Cursor
`.cursor/mcp.json`, a Goose `--with-extension`, a Codex `config.toml`
block — and injects the required credentials from the encrypted vault.

The Figma wireframing setup is the motivating example: it is one Extra
(`figma-wireframing`) = the `figma-wireframing` skill + the official
Figma MCP server + a `figma-pat` credential. Today a user wires those by
hand, per machine, per agent; an Extra makes it one declaration.

Users control a **default set of Extras per workspace and per
repository** (repo defaults apply to every workspace that includes the
repo), and **add or remove** specific Extras per task at launch. Extras
are shared and discovered through the **Extras Marketplace** on the AH
website.

## Motivation & Principles

- **One declaration, every agent, every machine.** The pain this removes
  is exactly what we hit standing up Figma: an MCP server, a credential,
  and a skill file, replicated by hand per agent and per machine. An
  Extra is declared once and materialized everywhere.
- **Credentials are first-class, not env-var afterthoughts.** An Extra's
  secrets live in the encrypted, synced vault
  ([Credentials-Management](./Credentials-Management.md),
  [Platform-Login-and-Credential-Sync](./Platform-Login-and-Credential-Sync.md)),
  not in a plaintext `.mcp.json` env field.
- **Honest per-agent translation, never silent drop.** Where an agent
  cannot host part of an Extra (no MCP transport, no skills), the
  translator surfaces it as _unsupported_ per the
  [Agent-Capability-Model](./Agent-Capability-Model.md) honest-unknown
  discipline — it does not pretend the Extra is fully active.
- **Layered, but security-monotonic.** Extras carry code execution,
  network egress, and secret access, so **Extra grants are
  security-critical** ([Configuration](./Configuration.md) §"monotonic
  policy floor"): a lower-trust scope (a repo's `.agents/config.toml`)
  may _add a repo-appropriate Extra_ or _remove_ one, but must not
  silently grant itself a privileged Extra the user/org floor withholds.
  Removals and narrowing always win.
- **Marketplace trust is explicit.** Third-party Extras run code; their
  distribution, signing, capability auditing, and sandbox posture are
  designed in, borrowing the deferred adapter-marketplace framing
  ([Agent-Messaging-and-Presence-Adapters](./Agent-Messaging-and-Presence-Adapters.md)
  §"Adapter marketplace").

## The Extra Model

An Extra is a manifest plus its payload. The manifest is
source-format-neutral; the payload is whatever the pieces need.

```toml
# extra.toml
name = "figma-wireframing"
version = "1.0.0"
description = "Wireframe websites in Figma from a Website-IA."

[[skills]]                     # → agent-native skill files
path = "skills/figma-wireframing.md"

[[mcp_servers]]                # → agent-native MCP config
name = "figma"
type = "http"
url  = "https://mcp.figma.com/mcp"

[[credentials]]                # → vault-backed secrets, injected at launch
name = "figma-pat"
kind = "bearer_token"          # reuses Credentials-Management auth classes
scopes = ["file_content:read"]
inject_as = { env = "FIGMA_API_KEY" }

[[plugins]]                    # optional agent-native plugins/extensions
# ...

[requires]                     # capability facets the Extra needs
mcp = true
skills = true

[pricing]                      # OPTIONAL — present only for a PAID Extra
sku = "extra-figma-pro"        # platform price-catalog SKU; gates install/launch
```

- **Paid Extras** declare a `[pricing]` table with a `sku`. A free /
  skills-only Extra omits it. At launch the `sku` is checked against the
  platform entitlement (`GET /api/v1/orgs/:org/entitlements/:sku`) through an
  injectable `EntitlementSource`; an org that is **not entitled** to the SKU is
  **refused fail-closed** — no materialization, no credential injection —
  exactly like a revoked version. See the EX9 milestone.

- **Resolution** produces an _effective Extra set_ for a task (see
  Layering). **Translation** (per agent) emits the native artifacts.
  **Injection** places credentials into the launched agent's sandbox.
- Extras are **versioned** and content-addressed for provenance; the
  Marketplace distributes signed versions.

## Credential Integration

An Extra's `[[credentials]]` reuse the existing vault with **no new
crypto**: each secret is another sealed object with its own per-secret
DEK under the RUK → UMK → identity → DEK envelope
([Platform-Login-and-Credential-Sync](./Platform-Login-and-Credential-Sync.md)
§"Key hierarchy"), so it syncs across devices, shares to a team by
re-wrapping one DEK, and rotates independently. Adding a **new credential
type** (the Figma PAT/OAuth is the first beyond agent logins) is:

1. register the credential kind in the `(name, agent|service)` model
   (`bearer_token`, `oauth_subscription`, `api_key` classes already
   exist);
2. optionally add a **refresh adapter** — a per-service script that mints
   or rotates the credential via `ah browser`/`ah desktop` + AMPA,
   generalizing `ah credentials reauth --method web`.

At launch the resolved credential is materialized into the sandbox as the
Extra declares (`inject_as = { env = … }`, a keychain entry, or a config
file), never persisted in the repo.

### Migrating the Figma setup off a plaintext `.mcp.json`

The repo-root `.mcp.json` historically wired Figma the hand-rolled way — a
`figma-context` server with a plaintext env field:

```jsonc
// .mcp.json (the pre-Extras hand-wiring)
"figma-context": {
  "command": "npx",
  "args": ["-y", "figma-developer-mcp", "--stdio"],
  "env": { "FIGMA_API_KEY": "${FIGMA_API_KEY}" }
}
```

That entry carries **no secret in the repo** — `${FIGMA_API_KEY}` is an
env _reference_ that resolves from each developer's shell. The Extras path
replaces the reference (and the per-machine `export FIGMA_API_KEY=…` it
depends on) with a synced, sealed vault credential:

1. **Seal the token into the vault** (EX1). The token is taken from you
   here; it is never written to the repo:

   ```sh
   ah credentials add --service figma --credential figma-pat --kind bearer_token
   ```

2. **Add the shipped `figma-wireframing` Extra** (EX5). `ah` ships this
   Extra in its standard library at `ah-lib/extras/figma-wireframing/`
   (embedded in the binary), so it is installable from the shipped
   directory:

   ```sh
   ah extras add figma-wireframing --from ah-lib/extras/figma-wireframing
   ```

At launch (EX4) `ah` translates the Extra into each agent's native format
and injects the sealed `figma-pat` as the `FIGMA_API_KEY` env var into the
agent-spawned MCP — the same variable the `.mcp.json` entry named, now
sourced from the vault instead of a plaintext env field.

**Non-breaking transition.** The `.mcp.json` `figma-context` entry is kept
as-is (`.mcp.json` is strict JSON and cannot carry an inline comment), so
developers who still `export FIGMA_API_KEY` in their shell keep working
during the transition; the vault-backed Extra is the recommended path
going forward. (The Extra's `figma` MCP is the official remote Dev-Mode
server at `https://mcp.figma.com/mcp`, which reads+writes; the legacy
`figma-context`/Framelink stdio server was read-only.)

## Layering, Defaults & Per-Task Overrides

Default Extras are declared as config-layer sections, mirroring
`[bundles.<name>]` and resolved like `manager.auto-answer`
([Configuration](./Configuration.md)):

```toml
# .agents/config.toml (repo scope) — applies to every workspace including this repo
[extras]
default = ["figma-wireframing", "spec-review"]
```

- **Precedence** follows the standard chain (CLI > `--config` > ENV >
  repo-user > repo > user > system) — _except_ for the security-critical
  grant dimension, which obeys the **monotonic policy floor**: a
  lower-trust scope may narrow (remove) freely but may only _add_
  privileged Extras within the user/org floor.
- **Per-task overrides** are launch flags on `ah <agent>` /
  `ah agent start` (NOT a session command): `--with <extra>` /
  `--without <extra>`, resolved _after_ the config layers merge (the
  `manager.auto-answer` pattern) and mirrored by a REST field on task
  creation: **`CreateTaskRequest.extras = { with: [...], without: [...] }`**
  (serde default — omitting it falls through to the layered defaults),
  exactly as `manager.auto_answer` is carried on `CreateTaskRequest`.
- **Repo defaults propagating to every workspace** = the repo-scope
  `.agents/config.toml` layer, inherited by any workspace that includes
  the repo.

### REST surface

- **Task creation** gains the `CreateTaskRequest.extras` field above.
- **Extras management** (for the CLI, GUI, and Marketplace) adds
  endpoints under `/api/v1/extras` — list/info, add/remove on a scope's
  default set, install (fetch + verify + add-from-file), and publish
  (gated by `publication.approve`). Specified in EX5/EX6.

## Per-Agent Translation

At launch the translator materializes the effective Extra set into each
agent's native surfaces, hooking the existing `<agent>-setup` bootstrap
and `ah-lib`/`.agents` delivery:

| Piece      | Claude Code                      | Cursor             | Goose                     | Codex         |
| ---------- | -------------------------------- | ------------------ | ------------------------- | ------------- |
| Skill      | `.claude/skills/<name>/SKILL.md` | (n/a)              | (n/a)                     | (n/a)         |
| MCP        | `.mcp.json` entry                | `.cursor/mcp.json` | `--with-remote-extension` | `config.toml` |
| Plugin     | plugin install                   | extension          | `--with-extension`        | —             |
| Credential | env/keychain per `inject_as`     | env/keychain       | env/keychain              | env/keychain  |

The translator queries the [Agent-Capability-Model](./Agent-Capability-Model.md)
(`supports_skills()`, MCP/plugin facets) to decide feasibility; an agent
that cannot host a piece yields an honest _unsupported_ result, surfaced
to the user, never a silent no-op.

## Extras Marketplace

The AH website gains an **Extras Marketplace** to publish, browse, and
install Extras. Design borrows the deferred adapter-marketplace framing
(distribution, signing, capability auditing, dispute resolution) and:

- **Publishing an Extra outward is gated by `publication.approve`**
  ([Organizational-Context](./Organizational-Context.md)); org-internal
  Extras live in the versioned `.ah/org/` set.
- **Trust:** signed, versioned, content-addressed; the manifest's
  declared capabilities (which MCP servers, which credential scopes,
  which network egress) are the **audit surface**; third-party Extras run
  under the sandbox posture of
  [Inbound-Agent-Policies](./Inbound-Agent-Policies.md).
- **Paid Extras** (if any) entitle through the platform versioned price
  catalog (`platform/specs/Platform-Commercial.md`). A paid Extra declares
  `[pricing] sku`; the CLIENT-SIDE entitlement gate (EX9) consults an
  injectable `EntitlementSource` at launch and refuses an unentitled SKU
  fail-closed. The platform SKU catalog + per-SKU entitlement endpoint is the
  server side, tracked as PM1 (cross-repo `platform/`).

## CLI / GUI Surface

- `ah extras list | info <name> | add <name> [--from <path>] |
remove <name> | install <name>[@version] | publish` — manage the
  declared/default set. `--from <path>` adds an Extra from a local
  file/directory (the primitive the Marketplace install reduces to).
- `ah <agent> --with <extra> --without <extra>` and
  `ah agent start --with … --without …` — per-task overrides at launch.
- The GUI/web surface exposes the same, plus Marketplace browse/install.

## Testing Strategy

Per [Designing-Automated-Tests](../../docs/contributors/Designing-Automated-Tests.md):
land tests at the lowest meaningful layer, add non-negotiable
higher-layer coverage, and stay deterministic by mocking **only the
LLM** — everything else (CLI, launch, materialization, credential
injection, the agent binary, its tools/MCP) runs for real.

- **Lowest layer** — unit tests for the manifest parser/validator, the
  effective-set resolver, the `load_extra(path)` add-from-file primitive,
  the layered-config + policy-floor resolution, and each per-agent
  translator's materialization output, in `crates/ah-cli` /
  `crates/ah-agents`.
- **Higher layer** — real agents driven through the **LLM API Proxy**
  (scripted LLM responses) in the
  `tests/e2e-tests/acp-client-runs-scenario/` harness, in an isolated
  `AH_HOME` temp dir against a test vault, **matrixed across agents**.
  The flagship asserts an Extra resolves, its per-agent artifacts
  materialize, its credential is injected into the session sandbox
  (never into the repo tree), and — the load-bearing proof — the agent
  **surfaces the Extra to the model**: the proxy-captured LLM request
  contains the (fixture) MCP server's tool definitions in `tools` and the
  skill's name/description in the `system` prompt, **keyed by the
  Agent-Capability-Model** (MCP-capable agents assert the tools,
  skill-capable agents assert the skill, unsupported cells assert honest
  absence). `--without` removes them from subsequent requests; teardown
  leaves a clean home.
  - **No new proxy introspection endpoint is required.** This reuses the
    existing **LLM-Request-Capture** surface: the captured `request.json`
    already carries `tools` + `system`, and tests already inspect tool
    definitions (`capability_registry_fixtures.rs`). Point
    `LLM_API_PROXY_AGENT_REQUESTS_DIR` at a temp dir for the run and
    assert on the captured request. Per-API-style shape differences
    (Anthropic vs OpenAI `tools`/`system` layout) reuse the proxy's
    existing normalization (`live_api_styles` / `live_translation`); the
    only test-side addition is a small helper that extracts "does this
    request advertise tool T / skill S" per agent.

Adding an Extra from a **local file/directory** is the first-class
primitive; the Marketplace install reduces to fetch → verify →
add-from-file, so both share the one integration-tested path.

## Executors

Agents run on **executors**, so an Extra must be live _there_, not only on
the client. Both halves reuse existing machinery: credentials ride the
**cross-executor vault sync** (the vault is already "available to every
agent session on every executor" —
[Platform-Login-and-Credential-Sync](./Platform-Login-and-Credential-Sync.md)),
and the Extra's payload (skill/MCP/plugin definitions) is delivered to and
materialized **on the executor** as part of launch. Injection therefore
happens on the executor, for the session lifetime, and is never persisted
in the repo.

### Network egress for third-party Extras

A third-party Extra that declares `http`/`sse` MCP servers needs those hosts
reachable, but nothing else — a third-party session must not get open network.
On Linux this is enforced with a **DNS-informed dynamic per-host egress
allowlist** running entirely inside the session's network namespace (the
`toFQDN` / Cilium / Alibaba-OpenSandbox `dns+nft` pattern):

- **A filtering DNS resolver in the netns.** The session already has a private
  netns with a slirp4netns uplink (`tap0`) and the slirp resolver at
  `10.0.2.3`. A small forwarding resolver binds a netns-local `127.0.0.1:53`
  and the guest's `/etc/resolv.conf` is pointed at it (and `nsswitch.conf`'s
  `hosts:` line is forced to `files dns`, with any host `nscd` socket hidden, so
  glibc actually reaches it). Per query it parses the QNAME and checks it against
  the Extra's declared MCP-host allowlist (exact + `*.suffix` wildcard /
  `matchPattern`). **Allowed** → forward upstream and, for every A/AAAA answer,
  add the IP to an nftables **dynamic set with `flags timeout`** (timeout =
  `max(DNS TTL, a configured min-TTL floor)`); then return the answer.
  **Denied** → return `NXDOMAIN` so the guest cannot resolve the name.
- **Deny-by-default nftables.** The `output` chain has `policy drop` and accepts
  only: loopback (guest↔resolver), the resolver's **firewall-marked** upstream
  DNS (so the guest cannot bypass the filter by querying `10.0.2.3` directly),
  and `ip daddr @allowed_egress` / `ip6 daddr @allowed_egress6` — the dynamic,
  timeout-flagged sets the resolver populates. Everything else is dropped.
- **CDN rotation is tracked automatically** because every re-resolution
  refreshes the set with the current IPs and a fresh timeout — the exact
  brittleness of resolving hostnames to IPs once at launch.

The base allowlist that seeds this resolver is NOT only the Extra-declared MCP
hosts: whenever the egress firewall is active it **always also includes the
agent's own LLM endpoint host** (the `--llm-api`/proxy URL when set, otherwise the
agent's provider endpoint — `api.anthropic.com`, `api.openai.com`, ...). Without
it the deny-by-default ruleset would block the agent's own model traffic and the
sandboxed agent could not function. This is minimal — only the LLM endpoint is
always-allowed; every other host still requires an Extra declaration or a runtime
domain grant — and is documented under EG3 in
[Egress-Broker](Sandboxing/Egress-Broker.md).

Everything runs in-netns (resolver + nftables + guest share the netns), so the
slirp4netns guest→host-loopback restriction (which blocked an out-of-netns SNI
broker) does not apply, and no TLS MITM is required. Setup is **fail-closed**:
if the resolver or the ruleset cannot be installed the session is aborted rather
than run with unrestricted network. Because the ruleset is installed by exec'ing
`ip`/`nft` from the sandbox grandchild — which runs **non-root inside the user
namespace** under the production `uid_map = "<uid> <uid> 1"` — the setup raises
`CAP_NET_ADMIN` into the **ambient** set of those forked helpers so the capability
survives `execve` (a non-root euid otherwise loses it on exec of a no-file-caps
binary, which fail-closed every real launch until EG4); the raise is scoped to the
`ip`/`nft` children only, and the guest still execs with all ambient caps cleared.
See [Egress-Broker](Sandboxing/Egress-Broker.md) (EG4) for details. A third-party set with **no** declared
`http`/`sse` host has nothing to allow, so the coarse posture keeps network
entirely off (deny-by-default, never open). First-party / no-Extras sessions are
unchanged. **macOS** has no per-host egress primitive (SBPL `network-outbound` is
IP-literal, no SNI), so the macOS launch path keeps the coarse clamp for any
restricted posture rather than faking per-host enforcement.

The enforcement is layered into tiers of increasing strength: **(1)** static-IP
allowlist (resolve declared hosts once at launch — the EX8 interim, superseded);
**(2)** DNS-informed dynamic allowlist (the mechanism above — EX8b, current);
**(3)** a transparent **SNI-inspecting proxy** in the netns (the full brokered-
egress tier — [Sandbox-Profiles](./Sandbox-Profiles.md), follow-up). The honest
residual of tier 2 is that DNS-based filtering authorizes _IPs_ keyed on the
_name the guest asked for_; it does not verify the TLS **SNI** actually sent, so
domain-fronting, a shared-CDN edge IP reused by an unintended origin (the
shared-IP class), or a guest that does its own **DoH/DoT** resolution can still
reach an origin the allowlist did not intend. Tier 3 (SNI inspection in the
netns) closes that gap and is the ultimate hardening step.

## Cross-References

- [Extras.milestones.org](./Extras.milestones.org) — the implementation plan (EX0–EX7).
- [Credentials-Management.md](./Credentials-Management.md), [Platform-Login-and-Credential-Sync.md](./Platform-Login-and-Credential-Sync.md) — the vault this reuses.
- [Configuration.md](./Configuration.md) — the layering + monotonic policy floor.
- [Agent-Capability-Model.md](./Agent-Capability-Model.md) — consumed for per-agent feasibility.
- [Organizational-Context.md](./Organizational-Context.md) — `publication.approve` gate.
- [Inbound-Agent-Policies.md](./Inbound-Agent-Policies.md) — sandbox posture for third-party Extras.
