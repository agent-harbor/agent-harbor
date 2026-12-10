# Threat audit tm-ah-supply: Extension, MCP and plugin supply chain (2026-12-10)

Session `tm-ah-supply`, light mode, code reading only.
Nothing was built, run or probed.
The audit ran in two sessions. The first stopped at an account limit after its
two sweep readers had reported. The second re-ran the confirmation and filed.

## Tips

- agent-harbor `agents` read at **c6725f1631**
  (`c6725f1631ce3ed8699d3b07c7a04b55a92a3d89`, 2026-12-10 22:50 +0200).
  The brief named 455b516656, which is an ancestor.
- Every citation below is `path:line@c6725f1631` unless it says otherwise.

## Surfaces read

- **Identity, signing, install and update**: `crates/ah-extensions/src/`
  (`market.rs`, `manage.rs`, `install.rs`, `payload.rs`, `update.rs`,
  `update_policy.rs`, `revision.rs`, `part_requests.rs`, `grants.rs`,
  `provenance.rs`, `revocation.rs`, `store.rs`, `resolver.rs`, `floor.rs`,
  `enablement.rs`, `site_pack.rs`, `site_pack_promotion.rs`, `schema.rs` in
  parts); `crates/ah-cli/src/extensions/` (`commands.rs`, `enablement.rs`,
  `grants.rs`, `options.rs`, `site_pack.rs`); `crates/ah-cli/src/{extensions_resolve,role_extensions}.rs`;
  `crates/ah-cli/src/agent/{extensions_launch,extensions_remote,extensions_entitlement,start_direct_remote_extensions,start_launch_extras}.rs`;
  `crates/ah-cli/src/browser_site_pack.rs` (trust decision only);
  `crates/ah-hosted-catalog/src/lib.rs`; `crates/ah-cli/src/cloud/registry.rs`.
- **Hub**: `crates/ah-rest-server/src/{extension_install,extensions_consume,extensions_entitlement,plugin_tenancy,plugin_host_supervisor,plugin_forge_github,plugin_sessions,plugin_core_services,plugin_repositories,plugin_intents}.rs`;
  `crates/ah-rest-server/src/handlers/{extensions,extension_install,extensions_defaults,site_pack_approvals,config_reload}.rs`;
  route table and middleware (`server.rs`, `middleware/tenant.rs`, `sdk_auth.rs`, `data_auth.rs`) in parts.
- **Runtime**: `crates/ah-plugin-host/src/`, `crates/ah-plugin-protocol/src/`,
  `crates/ah-mcp-connector/src/`, `crates/ah-mcp-egress/src/`,
  `crates/ah-org-context/src/lib.rs`, `crates/ah-context-channel/`;
  `crates/ah-extensions/src/{gateway_launch,gate,approved_call,connector_capability,runtime_grant_projection,agent_config_pieces,builtin}.rs`;
  `crates/ah-cli/src/extensions/{gateway,gateway_policy,connector_call,wrapped_mcp}.rs`.
- **Read via `git show` for reachability**: `js-libs/plugin-host/src/{serve.ts,live-services.ts,worker.mjs}`,
  `crates/ah-agents/src/extensions_translate.rs`, `crates/config-core/src/provenance.rs`,
  `crates/ah-config-types/src/policy_floor.rs`, `crates/ah-domain-types/src/extra_capability.rs`,
  `crates/ah-rest-api-contract/src/types.rs` (install request),
  `webui/app/src/components/marketplace/` (install and grants screens).

## Model and spec sections checked

- `docs/Security-Review-Threat-Model.md`: assets, trust boundaries, actors,
  required invariants (canonical identifiers before path construction,
  restrictive credential file modes).
- `specs/Extensions.md`: capability grants and where the owner grant lives
  (514-740), update policy (660-676), enablement floor and pins (1002-1025),
  options (1116-1204), site packs and SITE-AREQ3 (1284-1340), promotion
  (1511-1600), marketplace and the immutable verified payload boundary
  (1876-2050), executors and network egress for third-party Extensions
  (2145-2236).
- `specs/CLI/extensions.md`; `specs/Plugin-Framework.md` (PF-AREQ5, staging
  under the `ah-plugin.json` id, security model 2040-2070);
  `specs/Extensions-Marketplace-WebUI.md`; `specs/ACP.extensions.md`;
  `specs/Department-SaaS-Connectors.md` (gated executors, proposals);
  `specs/Credential-Threat-Model.md`; `specs/Sandboxing/Sandbox-Spec.md`
  (backend refusal, 186-198).

## Method

Two sweep readers worked in parallel. One covered identity, signing,
install, update, catalog and hub routes. The other covered what runs where,
credentials, escalation through tool metadata, and egress. The lead traced
the trust anchor and the repository-config enablement layers. Every filed
finding was re-read at the tip by a separate confirmer, which had to agree on
the defect, the actor's reach and the severity. One confirmer covered C1-C6
and another D1-D6. Candidates that were not confirmed, or were confirmed only
at low severity, are under Deferred.

## Answers to the brief's questions

Where an answer is not backed by a filed or deferred item, it rests on one
sweep reader's trace, not on a second read.

- **Identity.** HELD, fix pending. `<!-- 4b: neutralised -->`
- **Signatures.** HELD, fix pending. `<!-- 4b: neutralised -->`
- **Config layers.**
  - User and org config enable anything.
  - Repository scope may add only non-privileged Extensions, or privileged
    ones the user/org floor already permits (`schema.rs:2057-2074`,
    `floor.rs`); repository-scope `[plugin-host]` settings are refused.
  - Repository scope may set option values, including ones a trusted
    Extension interpolates into MCP `command`/`url` (deferred 10).
  - **Org administrator fragment**: HELD, fix pending. <!-- 4b: neutralised -->
- **What runs where.**
  - Local launches materialize stdio MCP servers into the agent's native
    config, so they run in the session sandbox.
  - The approved-call executor runs in a fresh Linux sandbox reached only
    through the broker.
  - UI plugins run on the server as Node worker threads under the server's
    user, unconfined (deferred 1).
  - Site packs run in the browser host with the profile's logins.
- **Escalation through MCP metadata.** Nothing found.
  - No MCP tool, connector tool, plugin RPC or context-channel message lets
    a sandboxed agent write Extension config, grants or approvals, or
    trigger an install.
  - The session listener refuses session tokens on non-data routes
    (`crates/ah-rest-server/src/data_auth.rs:2528-2534`).
  - Intent forms carry no install or config action, and upstream MCP tool
    drift is only logged.
- **Site packs and plugins.**
  - Pack scripts are payload, so they are covered by the signature.
  - Promotion and publication gates are bound to the pack hash, identity
    and target.
  - The JS plugin host verifies no identity or digest when it spawns a
    plugin (`js-libs/plugin-host/src/serve.ts:616-640`). The Rust
    `ah-plugin-host` digest pin plus `execveat` is sound, but has no
    production caller.
- **`ah-mcp-egress`.** It enforces nothing in this repository: no crate
  depends on it. Its relay consumer lives in `platform/` and is recorded
  there as an M26 residual (`crates/ah-mcp-egress/src/lib.rs:36-43`).
  - Its doc says llm-api-proxy is its in-repo integration. That proxy only
    names it in a comment (`crates/llm-api-proxy/src/response_rehydrate.rs:49`)
    and uses `ah-config-types`' witness instead.
  - Local third-party egress is enforced by sandbox-core's DNS filter and
    nftables (Linux), with network off on macOS.

## Findings (filed, confirmed)

Ranked by what a listed actor gains. Each was reported to the audit coordinator
on confirmation and is claimed as `tm-ah-supply`.

| #   | Severity | Actor | Live? | Finding                                    | Issue |
| --- | -------- | ----- | ----- | ------------------------------------------ | ----- |
| 1   | held     | held  | held  | a security record held until its fix lands | held  |
| 2   | held     | held  | held  | a security record held until its fix lands | held  |
| 3   | held     | held  | held  | a security record held until its fix lands | held  |
| 4   | held     | held  | held  | a security record held until its fix lands | held  |
| 5   | held     | held  | held  | a security record held until its fix lands | held  |
| 6   | held     | held  | held  | a security record held until its fix lands | held  |

## Deferred (ranked; not filed)

"Confirmed" means the second reader agreed on the mechanism; these are held
only by the six-issue cap or their severity. "Unconfirmed" items were seen by
one reader only.

1. **UI plugins run unconfined as the server user, while install records
   them as confined.** Confirmed in part.
   - Install says the plugin host "confines" a UI plugin and records
     `RuntimeConfinement: Passed` unconditionally
     (`crates/ah-rest-server/src/extension_install.rs:333-344, 394`).
   - In fact plugins are Node workers with the full API, under the server's
     user id (`plugin_host_supervisor.rs:375-413`,
     `js-libs/plugin-host/src/live-services.ts:827`, `worker.mjs:73`). They
     can reach the token file (`plugin_forge_github.rs:90-92`), the
     server's database (every tenant) and other plugins' code.
   - Correction: reading the server's `/proc/<pid>/environ` is defeated for
     `ah`-run servers, because the forge token is a server secret scrubbed
     at start (`ah-proc-contain/src/server_secrets.rs:35-45`).
   - The spec admits "trusted-ish" plugins until X10
     (`specs/Plugin-Framework.md:349-352, 2045-2050`). The gap is the
     "confined" verdict feeding the grant decision.
   - Latent (`experimental.plugins`). Medium; high if a multi-tenant
     deployment runs plugins.
2. **Grant-blocked UI plugin parts are still staged and run; plugins grant
   themselves capabilities.** Confirmed in part.
   - `activate` stages every id and only logs blocked parts
     (`extension_install.rs:575-591, 620`). With no enablement file, the
     host runs every discovered plugin for the default tenant
     (`serve.ts:667-696`). This contradicts `specs/Extensions.md:563-565`
     ("never loaded").
   - `sessions.read`, `repositories.read` and core services are granted
     from the plugin's own `hello` manifest
     (`plugin_host_supervisor.rs:952-966`), outside the owner envelope.
   - Per-line tenant and plugin tags are trusted. This adds nothing beyond
     item 1 for a malicious plugin.
   - Latent. Medium.
3. **Code-bearing manifest tables are not capability requests.** Confirmed.
   - Affected tables: `[[site_packs]]`, prompt programs,
     `[[project_materializers]]`, hooks, commands,
     `[[executor_credentials]]`, gate maps and `connector_policy`
     (`part_requests.rs:181-244`, `revision.rs:262-279`).
   - They count as "package payload", so
     `auto-update-only-with-the-same-capabilities` treats a change to them
     as same-capabilities (`update_policy.rs:403-408`). The install
     approval screen does not list them. No `gate.operations` capability
     exists (`specs/Extensions.md:651-655`).
   - Narrowly gated: the policy defaults to `only-manual-update`, can be set
     only through the API on install, and no automatic updater exists.
   - Medium.
4. **The plugin host never learns admin disables, revocations or
   withdrawals.** Unconfirmed.
   - `regenerate_host_file_from_config` has no caller
     (`plugin_tenancy.rs:513-523`), and a config reload only re-projects
     options (`handlers/config_reload.rs:247-257`).
   - Separately, after a restart `sync_to_host_file` drops other tenants'
     enablement (`plugin_tenancy.rs:163-175`).
   - Latent.
5. **Revocation does not reach installed copies.** Confirmed.
   - Re-installing a revoked version fails at verify, before the
     revocation merge (`manage.rs:685-690` vs `:717-727`), so the local
     launch list never learns of it.
   - The server and plugin host never consult revocations for staged UI
     plugins.
   - There is no publisher or key revocation (`revocation.rs:48-64`), yet
     `ah extensions revoke` prints "refused at install and at launch"
     (`commands.rs:93-110, 234-237`).
   - Low to medium.
6. **Publisher signing key storage**: HELD, fix pending. `<!-- 4b: neutralised -->`
7. **An install approval is not bound to the plan the person saw.**
   Confirmed.
   - `ExtensionInstallRequest` carries no revision or publisher
     (`ah-rest-api-contract/src/types.rs:12850-12872`).
   - A swap needs filesystem write to the registry, because publish
     refuses to rewrite a version.
   - Low.
8. **Launch-time trust in installed Extensions**: HELD, fix pending. `<!-- 4b: neutralised -->`
9. **Extension name resolution**: HELD, fix pending. `<!-- 4b: neutralised -->`
10. **Repository-scope option values reach a trusted Extension's MCP
    `url`, `command`, `args`, `env` and `headers`.**
    - Flow: `extensions_launch.rs:449-490` builds the values;
      `crates/ah-agents/src/extensions_translate.rs:759-790` substitutes
      them. String options have no type constraint
      (`schema.rs:2181-2200`).
    - The spec allows options at repo scope (`specs/Extensions.md:1121-1131`).
      Only an Extension that interpolates options into its command is
      exposed, and none in-tree does.
    - Latent. Low.
11. **Per-role Extension sets bypass enablement checks.** They are taken
    from config and skip the floor, revocation and disabled checks
    (`crates/ah-cli/src/role_extensions.rs:46-106`, consumed at
    `start_launch_extras.rs:347-408`). Nothing reads role directories from
    a repository yet. Latent. Low.
12. **`confirm_unsigned_install` proceeds under `warn` in a non-TTY
    without `--yes`** (`commands.rs:56-71`). The help says `--yes` is
    required (`:196, :230`), but the code comment says proceeding is
    intended. Info.
13. **The daemon's plugin host may run a repository's
    `node_modules/.bin/tsx`** via `find_upwards`
    (`plugin_host_supervisor.rs:116-123`), depending on the daemon's
    working directory. Unconfirmed; see Could not check.
14. **The hub shares one store and one plugins directory across orgs**, and
    install allows the same name in several orgs
    (`extension_install.rs:404-428`). Latent: multi-tenant install is not
    offered yet (`specs/Extensions.md:597`).

**Already recorded (evidence only):**

- **Extension publish route**: HELD, fix pending. `<!-- 4b: neutralised -->`
- a security record held until its fix lands.
- `issues/2026-10-31-other-spawns-still-inherit-the-servers-secrets.org`:
  the environment half of deferred 1. The standalone `ah-rest-server`
  binary is still not covered.

## Checked and found sound

- **`Registry::verify`.**
  - Recomputes the identity from captured bytes, checks the name/version
    path, uses strict Ed25519, requires the v2 sidecar to agree, and checks
    revocation.
  - `VerifiedArtifact` is immutable and materializes only captured bytes.
  - Publish reserves the version (mkdir, no clobber) and refuses a re-key
    under a lock.
- **EX18 install.** Refuses v1 signatures, requires every hard check,
  refuses foreign grants, and does a compare-and-swap. REST update checks
  publisher continuity, an immutable version and numeric order.
- **REST owner-record writes.** Require owner/operator and are org-scoped.
  SDK tokens cannot reach `/extensions*` (`sdk_auth.rs:933-962`).
- **Approved-call executor and connectors.**
  - The executor is Linux-only, runs in a fresh sandbox with an
    environment built from the plan and network limited to the broker
    port, and fails closed elsewhere (`extensions/connector_call.rs`).
  - `ah-mcp-connector` uses a fixed origin, follows no redirects, goes only
    through the proxy, and has a locked argument grammar.
  - A built-in connector's server resolves only beside the canonical `ah`
    (`gateway_launch.rs:517-552`).
- **Proposals.** The server re-evaluates policy, and approval needs an
  owner credential the sandbox hides.
- **Site-pack gates.** Promotion and publication approvals are bound to
  pack hash, identity and target. The generic publish refuses site packs.
- **Out of scope.** `ah-hosted-catalog` is PostgreSQL naming only, and
  `ah-cli/src/cloud/registry.rs` is the cloud-session registry; neither is
  part of the Extension supply chain.

## Could not check

- Whether an agent session can run `ah extensions` against the user's real
  store: the effective `$AH_HOME` in managed homes and the sandbox write
  policy.
- Hosted cells: whether any enables `experimental.plugins`, whether
  `$AH_HOME` is writable there, and the daemon's working directory
  (deferred 13).
- How the JS plugin host keys plugins: directory name or manifest id.
- Node worker stdout forwarding and `/proc` and ptrace readability at run
  time.
- Copilot `trusted_folders` (`crates/ah-agents/src/copilot.rs:147-163`) as
  an analogue of the known Gemini CLI workspace-trust issue.
- WebUI sanitization of plugin web frames.
- Whether a devcontainer session can reach the daemon's main port. That
  belongs to the daemon IPC or sandbox audit.

<!-- cspell:ignore neutralised -->
