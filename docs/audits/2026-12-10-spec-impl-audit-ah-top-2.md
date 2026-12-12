# Spec-vs-implementation audit ah-top-2: the top-level `specs/C*.md` (2026-12-10)

<!-- cspell:ignore Zeroizing rpassword Yubi passrole Untaggable canonicalisation ahsbx commandstart -->

Audit session `audit-ah-top-2`.
Read-only audit of the 29 top-level specs whose names start with C (plus
`specs/config.schema.expected.json`) against the code and its tests.

- **Revision audited:** `origin/agents` @ `0abed1535a29`. Every finding was re-checked against
  `origin/agents` @ `3ea0520f0533` before filing: no file any issue cites changed in between,
  and none of the issues that landed meanwhile duplicates one of these.
- **Method:** six auditing sub-agents, one per group of specs below. They read, grep and use
  git log only, with no builds and no test runs. Each DIFFERS / MISSING / CONTRADICTS finding
  was searched in `issues/` (open and resolved), in the spec's open items, in the milestones
  and in the shared audit claim ledger before an issue was drafted, and the session that
  drafted it claimed it there.
- **Not filed as defects:**
  - Gaps the spec itself marks as planned, or that a not-yet-done milestone plans. The ledger
    records these as "planned".
  - UNSPECIFIED findings. They are recorded below only.
- **Issues:** each finding's issue file is under `issues/` with the file name the group
  ledger gives (the group ledgers name the issue files without the `issues/` prefix).

## Totals

| Group     | Specs                                                                                                                                                                                                                                     | DIFFERS | MISSING (unplanned) | UNSPECIFIED | CONTRADICTS | Issues filed |
| --------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------- | ------------------- | ----------- | ----------- | ------------ |
| g1        | Configuration.md, config.schema.expected.json                                                                                                                                                                                             | 4       | 2                   | 4           | 3           | 8            |
| g2        | Credentials-Management.md                                                                                                                                                                                                                 | 2       | 2                   | 4           | 1           | 5            |
| g3        | Credential-Automation, -Automation-Discovery, -Minting-and-Sync, -Threat-Model, Credentials-Integration-Audit, -Integration-Guide, Connector-Credential-Matrix                                                                            | 12      | 1                   | 8           | 1           | 13           |
| g4        | Cloud-VM-Adapter-Protocol, -Adapters, -AWS-Account-Contract, -Base-Images, -Bootstrap-Wire, Cloud-Setup-Mixins                                                                                                                            | 10      | 1                   | 3           | 3           | 5            |
| g5        | Chat-History-Sync-State, Chat-History-Account-Key-Migration, Communication-Channels, Cross-Agent-Messaging, Coordinator-Agent                                                                                                             | 4       | 6                   | 6           | 1           | 5            |
| g6        | Cargo-Target-Lifetime, Cargo-Workspace-Guidelines, Clickable-Identifiers, CLI-FS-Snapshot-Provider-Selection, CLI.md (index only), CLI-Repository-Selection, Command-Execution-Tracing, Composable-Branch-Agent-Workflow, Cursor-Launcher | 7       | 6                   | 6           | 4           | 11           |
| **Total** | 29 of 29 specs                                                                                                                                                                                                                            | **39**  | **18**              | **31**      | **13**      | **47**       |

The counts include findings that were already recorded elsewhere and findings folded into
another issue, so there are fewer issues than findings.

**Security-relevant issues:**

- `2026-12-10-a-foreground-ah-agent-start-hands-the-exported-vault-passphrase-to-the-agent.org` (high)
- `2026-12-10-the-in-guest-enrollment-sends-its-token-without-checking-the-server-tls-pin.org` (high)
- `2026-12-10-credentials-remove-agent-name-without-a-vault-deletes-the-first-account-of-that-name-whatever-its-agent.org` (high)
- `2026-12-10-aws-session-launches-leave-imdsv1-enabled-unless-require-imdsv2-is-configured.org` (medium)
- `2026-12-10-vault-sync-pull-does-not-detect-a-relay-rollback-or-deletion.org` (medium)
- `2026-12-10-the-vault-identity-token-is-taken-on-argv-and-stored-in-plaintext-in-the-group-readable-enrollment-registry.org` (medium)
- a security record held until its fix lands
- `2026-12-10-command-execution-shell-security-critical-yet-repo-scope-chooses-the-interpreter.org` (medium)
- `2026-12-10-cross-agent-message-to-a-human-skips-the-approval-gate-and-manager-mediation.org` (high, an authorization gap)

**Coverage limits, which the next audit should pick up:**

- Configuration.md: about 25 config sections in lines 2079–4816 and 5470–5911 were spot-checked only (see g1).
- Chat-History-Sync-State.md: §5.2–5.4 and §6.2–6.3 were not traced line by line.
- Credential-Threat-Model.md: controls 2, 4, 6, 7, 10, 11 and 13 were not checked.
- Cloud-VM-Adapters.md: the plain-base-instance sections were only skimmed. Cloud-VM-Bootstrap-Wire.md: §9–§11 were only skimmed.
- Anything that needs a live provider, a real AWS account or the external image repository.
- Each group's "Could not check" list below.

## Ledger — group g1 (ah-top-2, 2026-12-10) — agent-harbor @ 0abed1535a29

### specs/Configuration.md

#### Overview / Locations / user-config-location (lines 1-104)

- OK: system paths per OS, user paths per OS, AH_HOME override, AH_USER_CONFIG_LOCATION > system key, rejected-value fallback w/ warning, `xdg`/`platform`/`~/`/absolute values, stranded-file notice (crates/config-core/src/paths.rs:200-345,500-585).
- DIFFERS: Windows `~/.config` precedence resolves `~` from HOME, not USERPROFILE (paths.rs:559) -> issues/2026-12-10-windows-user-config-tilde-dot-config-uses-home-not-userprofile.org (low)
- UNSPECIFIED (folded into the issue above): Linux platform path uses XDG_CONFIG_HOME even when it is empty (relative path).

#### Repository discovery (106-158)

- OK: `discover_repo_root` with VCS markers `.git`/`.hg`/`.bzr`/`.fslckout`/`_FOSSIL_`, canonicalized start (paths.rs:95); None outside a repo.

#### Admin-enforced values / typed CLI values / managed layer / host layers under test (160-365)

- OK: value-free typed refusals "takes …; the value given is not one", range/pattern/enum text (cli_value.rs:110-375); trusted-scope refusal for plugin-host (config_commands.rs:525-539).
- OK: managed layer: AH_MANAGED_CONFIG absolute-only + warning, users/<account>.toml beside system file, unsafe account names rejected, withheld under test run (paths.rs:436-490).
- DIFFERS: under a test run the system layer is withheld, but its `user-config-location` is still read and moves the user config path (paths.rs:221/495) -> issues/2026-12-10-test-runs-still-honor-host-system-user-config-location.org (medium)
- Not checked in detail: the pin write-refusal wording in each writer (onboard, TUI, extensions, breakage-reports).

#### Layers and precedence (366-436)

- OK: Scope enum order BuiltIn<System<Managed<DbOrg<DbTeam<WorkspaceFile<User<DbWorkspace<Repo<DbRepo<RepoUser<Env<CliConfig<Flags (provenance.rs:40), the same as spec items 14..1; foundation-upward pin masking (lib.rs:716-1000).

#### Writing configuration files (438-533)

- OK: symlink chain resolution (max 40 hops), read-only target error, temp+fsync+rename+dir fsync, SHA-256 fingerprint, renameat2 EXCHANGE / renamex_np SWAP / ReplaceFileW, 5-conflict bound, sidecar <file>.lock flock/LockFileEx, check-then-rename fallback (writer.rs).
- MISSING: "`ah config --explain` and debug logs record which commit method was used": CasReport.method is never logged or shown -> issues/2026-12-10-config-writer-commit-method-never-recorded.org (low)

#### A layer that does not load (535-592)

- OK: discovered layers are skipped with a stderr warning, --config is refused (lib.rs:568-640); retired `extras` table fault (loader.rs:237).

#### Security-critical keys / monotonic floor (594-847)

- OK: SecurityCriticalKey macro covers `sandbox.*`, `secret-shielding.*`, `monitoring.*`, session.trust-class, `repo.llm-policy.*`, network.allow-dynamic-domains, agent-session-user, `repository-fetcher.*`, badges merge-detector, `breakage-reports.*`, account-limits fallback-exercise/probe, credentials storage-path/minting/crypto, screen-activity, interventions cloaking, anti_halting on_silence, `telemetry.otel.*`, semantic-index embedding keys, intents.from-links.session-popup, agent-config SC keys (crates/ah-config-types/src/policy_floor.rs:686-2000).
- MISSING (planned): `servers.<name>.trust` / `allow-non-tee-managed`: specs/Hub-Trust.md is "☐ Proposed … Nothing here is implemented". Configuration.md lists them without a planned marker (wording nit only).
- MISSING (planned): `[fleet.remedies.rent]`: specs/Fleet-Balance/Compute-Remedies.md is "☐ Proposed". No code found.

#### Key scopes (849-1273)

- OK: key_scopes table: host keys, host-narrowable (probe.enabled TurnOff, probe.exclude-accounts and repository-fetcher.exclude AddExclusions), org_scoped flags, process-input admissions (key_scopes.rs:258-400); load_host_config (ah-cli/src/config.rs:758); AH_TASK_CONFIG and resolve_task_configuration (ah-rest-server/src/task_config.rs:62,215); report lines "key scope:" and "N refused by key scope" (config_commands.rs:901,1021).
- MISSING (planned: CKS-M3, milestones/2026-11-24-Configuration-Key-Scopes): organization-scoped values and `--org`.

#### Non-overridable pins (1275-1350)

- OK: foundation-upward masking with the lowest pinner winning; untrusted pins narrowed to the leaves the layer sets; refusals recorded as SetsNothing / SecurityCritical (provenance.rs:524-545; lib.rs layer_pins).

#### Database configuration source / file references / org (1352-1603)

- OK: config_fragments table keyed (org_id, scope, scope_key, fragment_name) with the scope CHECK, document, enforced, version, updated_by, updated_at (ah-local-db genesis migration:316); config_files table (ah-local-db/src/config_files.rs); DB repo vs in-tree conflict records (lib.rs ConflictRecord); ah-db:// virtual files (ah-prompt-assembly/src/virtual_files.rs).
- Not checked in depth: the commercial WebUI org projection, Postgres RLS.

#### Mapping rules (1605-1621)

- DIFFERS: the env overlay produces only flat top-level keys, so `AH_REPO_TASK_RUNNER` becomes `repo-task-runner`, not `repo.task-runner`, and no key inside a section can be set through the generic env layer (env.rs:10) -> issues/2026-12-10-env-overlay-cannot-set-nested-keys-ah-repo-task-runner.org (medium)
- UNSPECIFIED: unrelated `AH_*` variables (`AH_HOME`, `AH_TASK_CONFIG`, …) enter the merged document as top-level string keys (covered in the issue above).
- Wording nit: "JSON … replace dashes with underscores", but the JSON documents in code keep dashes ("task-runner"). Ambiguous, no issue.

#### Keys (1623-1708)

- Spot-checked OK: daemon.idleTimeoutSecs warning (ah-cli/src/daemon/idle.rs:43-101); network.quic-handshake-timeout reader (enrollment_pool.rs:3573); cloud.aws.limits default instance types and keys (ah-cloud-vm/src/aws_tags.rs:57-124); host scope entries for these keys.
- Not checked: each default/behaviour of the long enrollment.guest, `cloud.aws.*` and default-agents bullets.

#### Configuration Schema, Validation & Evolution (4827-4859) + specs/config.schema.expected.json

- DIFFERS (already recorded: issues/2026-10-05-the-checked-in-config-schema-describes-a-different-configuration-than-ah-validates-against.org, still open): the checked-in schema is rendered from the build.rs mirror (crates/config-core/build.rs:73+), not from the runtime SchemaRoot (crates/config-core/src/schema.rs). Still true at 0abed1535a29: 48 root properties, and sandbox, credentials, secret-shielding, monitoring, session, org, telemetry, notifications, inbox, spend, cloud and default-agents are missing, although SchemaRoot carries them.
- OK: schema_gate verifies (never rewrites) the file unless AH_UPDATE_GENERATED is set; `just regen-config-schema` exists (Justfile:3364).
- MISSING: `ah config schema --json`, and the ah lint/CI "Mutual Coverage Gate" -> issues/2026-12-10-ah-config-schema-command-and-spec-schema-coverage-gate-do-not-exist.org (low)

#### Command execution shell (5175-5245)

- OK: OS suffix list, unknown suffix rejected, string/array forms, platform default (ah-config-types/src/command_execution.rs:100-290; ah-starting-point/src/build_shell.rs); env spelling via the flat overlay (top-level key, so it works).
- CONTRADICTS: §Keys calls the key "Security-critical", but the closed SecurityCriticalKey set and the key's own Precedence section (repo wins) do not treat it so. In code a repository layer picks the interpreter for user-trusted shell-form branch hooks (rest_branch_cmd.rs:1433) -> issues/2026-12-10-command-execution-shell-security-critical-yet-repo-scope-chooses-the-interpreter.org (medium)

#### Agent session identity (5247-5394)

- OK (spot-checked): source labels configured|local-requester|inferred-from-workspace; deny-list (SYSTEM / S-1-5-18 / NETWORK SERVICE / wheel / …) in ah-core/src/session_identity.rs:88-1000; AH_AGENT_SESSION_USER through the env overlay (a top-level key, so it works).

#### Sandbox configuration (5553-5605)

- CONTRADICTS: Configuration.md says debug/containers/vm default `false` ("debug defaults to false (security)"). Code (sandbox.rs:437-454) and Local-Sandboxing-on-Linux.md / CLI/sandbox.md / CLI/server.md say `true` -> issues/2026-12-10-sandbox-debug-containers-vm-defaults-false-in-configuration-md-but-true-in-code.org (medium)
- OK: allow-network default false, allow-kvm default false, mode default dynamic.
- Not checked: host integrations/runquota (5606-5754), host-relative resource defaults (5755-5788).

#### Outbound secret shielding (5009-5099)

- OK: trust-tiered sources: refusal reasons workspace-relative / home-anchored / absolute / parent-traversal / wide-glob / env-var-reference in policy_floor.rs; open-time canonicalization and symlink refusal; 1 MiB per-file cap (llm-api-proxy/src/secret_shielding.rs:28-140); consent test ah-cli/tests/t_m20_secret_source_consent.rs.

#### [ask] / [history] / [import] / [screen-activity] / [milestones] / [research] (1710-1953)

- OK (spot-checked defaults): ask timeout 120, stream true, thinking-level instant, backfill 900/50 (ah-config-types/src/ask.rs:60-162); import concurrency 2, 4 MiB/s, 600 s, upload true, low-priority true (import.rs:27-121); research effective timeout 600 and deep-research true when deep research is requested (ah-cli/src/ask.rs:292-370, even though ResearchConfig::DEFAULT_TIMEOUT is 300 and deep_research_enabled() returns false; those accessors are not used on this path); screen-activity keys are security-critical (policy_floor.rs:1351-1366).
- UNSPECIFIED (cosmetic): the spec's ask.agent-preference example includes "grok"; DEFAULT_AGENT_PREFERENCE (ask.rs:161) does not. The spec gives no default, so no issue.

#### Model selection (6254-6334)

- OK: built-in names and `AH_MODEL_DEFAULT_*` overrides, empty treated as unset, openrouter `openai/` prefix, ANTHROPIC_PROBE (ah-domain-types/src/model_defaults.rs:15-80).
- UNSPECIFIED: model_defaults also has ZAI (glm-5.3) and MINIMAX routes with `AH_MODEL_DEFAULT_ZAI` / `AH_MODEL_DEFAULT_MINIMAX`, which are missing from the spec's table.

#### Proposed or planned items (noted, no issues)

- [router] section: MISSING (planned: milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org FM26, "nothing of it is built"). No [router] reader in code.
- manager.account / acp-command / claim lifetime, etc.: "☐ Proposed" (2372-2536); [voice.desktop] leader "☐ Planned" (2548); workspace-tools "☐ Proposed" (4779); SAC-M8 assembly launch prompt pending (3818, 3876); the Planned Changes sections (6142-6253).

#### [credentials] (3495-3580)

- CONTRADICTS (doc): the §[credentials] "Scope" bullet says a repository can set storage-path / crypto / minting and that trusted-scope handling is "not settled". §Security-critical keys (decided 2026-11-16) and the code (ah-credentials/src/config.rs:356 apply_trust_floor; policy_floor.rs:958-1008) apply the trusted-scope floor. issues/2026-10-27-repository-configuration-can-redirect-the-credential-registry-and-weaken-its-encryption.org is fixed -> issues/2026-12-10-credentials-section-scope-bullet-contradicts-the-trusted-scope-floor.org (low)
- Already recorded: a relative storage-path resolves against cwd (issues/2026-10-27-a-relative-credentials-storage-path-resolves-against-the-working-directory.org, open; the spec states it).

#### Servers / fleets (4861-4940)

- OK (spot-checked): `ah servers status` no-daemon message and JSON shapes (server_catalog.rs:92-221); key file store keys/<name>.apikey (server_catalog.rs:27-447).

#### [branch] (5396-5470)

- OK: hook trust tiering, consent store, grant-floor refusal, flag/env override trusted except under a grant (rest_branch_cmd.rs:1869-1990). See the command-execution-shell CONTRADICTS above for the interpreter gap.

#### [inbox] / [upgrades] (2663-2755)

- OK (spot-checked): AH_PRIORITY dedicated reader; per-layer default-priority validation error text (ah-cli/src/session_priority.rs:29, 971-986).

#### Behavior / Rust patterns (4817-4826, 5912-6130)

- OK: SubcommandOverrides trait (ah-cli/src/lib.rs:331); behaviour bullets match the precedence and writer findings above.

#### Could not check (time/scope; not audited in depth)

- [cloud], [bundles], [extensions], [agent-config], [manager], [voice.desktop], [areq-ledger], [supervision], [notifications], [task], logging keys, [project-materializers], [execution-profiles], [repositories], [repository-fetcher], [badges], [vcs-activity-metrics] (2079-3262): each section's defaults and validation messages were not compared key by key. Their scope / security-critical classification was checked via key_scopes.rs and policy_floor.rs.
- Repository LLM policy / credential switching (3264-3494), [credentials.account-limits] (3581-3725), [starting-point], [fleetctl], [prompts] (3801-4067), [llm-proxy] client/server (4073-4170), [monitoring], `[anti_halting.*]`, [breakage-reports], [semantic-index], [telemetry], [plugin-host], [sharing], [inbound-email], [captcha-solver], server-only sections, TUI keys, [tui.status-bar] (4171-4816).
- LLM provider presets (4941-5008), filesystem snapshots (5101-5131), static syscall interception (5132-5174), [[branch.ensure-privileged-session-prerequisites]] (5470-5552), sandbox host integrations / runquota / host-relative defaults (5606-5788), [sudo], [ui_broker] (5789-5818), example TOML (5819-5911).
- The per-writer pin refusal message text (onboard, TUI dialog, extensions, breakage-reports, background voice toggle) in §Admin-enforced values.
- Windows/macOS-only behaviour (ReplaceFileW, renamex_np): read only, not exercised.

#### Totals (specs/Configuration.md + specs/config.schema.expected.json)

- OK: ~30 requirement groups spot-checked.
- DIFFERS: 4 (3 drafted, 1 already recorded: the schema mirror issue of 2026-10-05).
- MISSING: 2 drafted; 4 planned (Hub-Trust `servers.*.trust`, fleet.remedies.rent, CKS-M3 org-scoped values, [router] FM26).
- CONTRADICTS: 3 drafted.
- UNSPECIFIED: 4 (empty `XDG_CONFIG_HOME`, unrelated `AH_*` variables in the env layer, ask agent-preference example, ZAI/MINIMAX model overrides).

## Ledger — group g2 (audit ah-top-2, 2026-12-10, @0abed1535a29)

### specs/Credentials-Management.md

#### Summary / Storage Structure / Account Metadata (lines 1-138)

- OK: `{config-dir}/credentials/{accounts.toml,keys/,temp/}`; dirs 0700, files 0600 (storage.rs:69-115, 435-455, 783-860); hierarchical `keys/{account}/{agent}.json|.enc` (storage.rs:461); (name, agent) uniqueness on add (commands.rs:3294-3311).
- OK: Argon2id defaults 64 MiB / 3 it / p=1, params + salt stored in envelope (crypto.rs:54-57, 157-190); `[credentials.crypto]` tunables (config.rs:292-331).
- DIFFERS (already recorded: ah-cli-a issues/2026-12-10-ah-credentials-encrypt-is-specified-as-aes-256-gcm-but-seals-xchacha20-poly1305.org): spec line 129 "AES-256-GCM"; code seals XChaCha20-Poly1305 committing AEAD (crypto.rs:144-190). Spec also self-inconsistent (config comment line 7733 says xchacha20 default).
- MISSING (specified as not implemented, spec line 7781+): `encryption-enabled` / `encryption-cipher` keys — spec self-declares not implemented; not a defect.

#### Under a test run (139-175)

- OK (spot check): refusal markers via `ah_domain_types::test_harness` referenced; not deeply verified.

#### CLI Commands (176-486)

- OK: add (Codex/Claude/Cursor/Grok/OpenCode refusal/Amp), import, list (grouped by agent, --compact global), verify (--json usage object commands.rs:5708), refresh-usage alias (--once ignored), reauth kind preservation / --allow-kind-change refusal + warning (commands.rs:5104-5146).
- SECURITY / DIFFERS (high): `remove <agent>:<name>` with no vault (NotInVault) re-resolves by bare name and can delete another agent's same-named account -> issues/2026-12-10-credentials-remove-agent-name-without-a-vault-deletes-the-first-account-of-that-name-whatever-its-agent.org
- DIFFERS (low): encrypt/decrypt/encrypt-status use bare-name `find_account`; second same-named account cannot be encrypted, bare name silently picks first -> issues/2026-12-10-credentials-encrypt-decrypt-resolve-only-a-bare-name-so-a-second-agents-same-named-account-cannot-be-encrypted.org
- CONTRADICTS (low): `remove <agent> <name>`, `encrypt --cipher`, `reauth cursor work` examples vs CLI/credentials.md and clap -> issues/2026-12-10-credentials-management-cli-examples-use-syntax-the-parser-rejects.org
- DIFFERS (minor, no issue): `list` human output omits last-used timestamp and "Total: N accounts" (commands.rs:4456-4540); spec 275 "Status indicators: Last used timestamp". Illustrative output; low value.
- MISSING (no issue; CLI/credentials.md, the owner of syntax, dropped them): remove "Confirmation prompt" / "Active session check" / "Backup suggestion" (spec 292-296). remove_account (commands.rs:4732) never prompts except for a login held by another device.
- UNSPECIFIED: encrypt ignores failure to delete plaintext (`let _ = remove_file`, commands.rs:5391) — noted inside the encrypt issue.
- UNSPECIFIED: `--passphrase <P>` accepted on argv for add/import/encrypt/decrypt/verify/reauth (visible in process listings); CLI/credentials.md documents it, so not a defect against this spec.

#### Security Considerations (7655-7718)

- OK: file permissions owner-only + validate_permissions (storage.rs:918-1000), Zeroizing buffers (crypto.rs).
- already recorded (ah-cli-a issues/2026-12-10-stale-credential-acquisition-temp-homes-are-never-pruned.org): "temporary acquisition homes are cleaned up".

#### Agent Session Integration (487-1175)

- OK (spot-checked): selection logic chain and `--accounts-strategy` (credential_selection.rs, account_resolution.rs; milestone RAR3 / M5); host-home projection dir `$AH_HOME/host-home-credentials/<agent>-<key>/` 0700/0600, registration/reclaim, Codex link layout, agy mirror (agent/start_host_home_projection.rs); placeholder credential roles.
- OK: Claude managed home never links/copies developer `~/.claude` credential (ah-agents/src/claude.rs:392-430 `prepare_session_claude_home` is now a no-op besides mkdir).
- Not audited in depth: § Remote proxy accounts (950-1175) — marked "🚧 Changing (UCP-Q1/Q4)" and owned by the `Remote-LLM-Proxy*.md` specs (other sessions).
- DIFFERS (minor, no issue): Error Handling messages (7929-7938) — code says "No active accounts available for {agent:?}" (credential_selection.rs:337) without the "Solution: ..." line. Illustrative text.

#### Managed homes / Git identity / Developer caches (1175-1383)

- OK (milestone M5 + managed_home_env.rs cited by spec): persistent `$AH_HOME/agents/<agent>/`, projection marker, re-import.
- MISSING (self-declared "unspecified and unimplemented"): git identity in managed home (1314-1326). Not a defect per brief.

#### Vault Account Registry (1383-1531)

- Deferred to `Vault-Account-*.md` (other specs). VAR-AREQ3 partly implemented, M27.5 HA planned -> MISSING (planned: M27.5).
- CONTRADICTS (status only, no issue): heading says "nothing is implemented except adoption" then "implemented in three phases" (1385-1391).

#### Multi-Account Selection Policy (1532-6586)

- OK: `score_account` / `select_assignments` / PolicyWeights defaults (selection.rs:154-237, 290, 751); hard exclusions; `max-concurrent-per-account` default 2 via `with_configured_cap`; strategies default|round-robin|highest-limit|balanced(alias auto) (ah-config-types llm_policy.rs:363-396).
- MISSING -> issues/2026-12-10-selection-policy-weights-are-not-configurable-per-agent-in-accounts-toml.org (low): "PolicyWeights configurable per agent in accounts.toml" (1641); also folds CONTRADICTS "accounts.toml's selection-strategy" (6385-6405) vs [credentials] config key.
- MISSING (planned: milestones/2026-11-15-Model-Access-And-Reserve-Planning.milestones.org MRP0-MRP16, no item done): MAS-AREQ1..6, 8 design (model-access map, reserve planning, entitlement gating, banked resets, forecast, depletion horizon, advisor). Section self-declares "🚧 Design".
- MAS-AREQ7 expiry-weighted: planned/partly in milestones/2026-11-14-Expiry-Weighted-Selection.milestones.org (not audited further).
- Five-hour / weekly admission: spec says implemented; not re-audited in depth (milestone 2026-11-30-Account-Binding-and-Selection-Gaps). Could not check fully.
- Known Gaps (6344-6406) self-declared: `concurrent_sessions` hardcoded 0 in single-account path; Codex 429 classification (D1..D3 filed in issues/).

#### Repository routing / Session affinity / Runtime switching (6587-7502)

- OK (milestone 2026-10-15-Repository-Account-Routing-and-Session-Affinity RAR1-RAR6 all [x]; spot-checked): routing rule schema (`remote-glob`, `organization`, `classification`; llm_policy.rs:185-208), policy filtering at launch/review/proxy, wait-out default 15m (agent/wait_out.rs:144), `0m` = switch immediately. Auxiliary surfaces: AH makes no own compaction/title LLM calls (milestone note).

#### TUI Integration — Account picker (7503-7590)

- OK: implemented (ah-tui view_model/account_switch.rs, account_popup.rs; REST account_picker.rs; tests ah-tui/tests/account_picker.rs). Spec status "☐ Planned (M13)" is stale — milestone says M13 landed 6736447b24a (doc staleness, no issue).

#### Health Monitoring (7591-7653)

- OK: ah health credentials section with recommendations (health/credentials.rs:300-510). Recommendation text `reauth <account>` vs spec `reauth cursor work` -> covered by the CLI-examples issue.

#### Configuration (7719-7816)

- OK: `[credentials]` keys storage-path, default-accounts, selection-strategy, `crypto.*`, selection.max-concurrent-per-account, switching.wait-out-session-limit-up-to, routing.rules (ah-config-types credential_storage.rs:340-480, deny_unknown_fields).
- already recorded (self-declared in spec + issues/2026-10-27-a-relative-credentials-storage-path-resolves-against-the-working-directory.org): relative storage-path.
- MISSING (self-declared): encryption-enabled / encryption-cipher.
- CONTRADICTS (already recorded in specs/Configuration.md:3547 "Read but not yet acted on"): spec presents `[credentials.auto-verify] on-start`/`interval` and `crypto.cache-ttl-secs` as working; nothing acts on them (health.rs:420 `_auto_verify_config`). No issue drafted (known/declared in Configuration.md).
- MISSING -> issues/2026-12-10-the-tui-credentials-default-credentials-setting-is-not-implemented-and-the-tui-schema-rejects-it.org (medium): `[tui.credentials] default-credentials` + `preferred = true`; TuiSection deny_unknown_fields.

#### Implementation Notes / Legacy / Testing (7817-7964)

- OK: per-agent payload formats are agent-native; legacy flat `keys/{name}.json` read fallback exists (`legacy_key_present`, commands.rs:4535).

### UNSPECIFIED (no issue)

- encrypt ignores plaintext-delete failure (commands.rs:5391) — mentioned in the encrypt issue.
- Passphrases accepted as `--passphrase` argv values (ps-visible); documented by CLI/credentials.md.
- Windows: no ACL enforcement on credential files (storage.rs:113, 983 only warns).
- `redact_tokens` in mint.rs is line-based; a token split across output lines/ANSI sequences would not be redacted (speculative, not verified).

### Could not check

- Five-hour/weekly admission gate correctness across all binding paths (large; owned by selection milestones).
- Remote proxy accounts section (950-1175) and Credential precedence details (owned by LLM-Request-Capture / Remote-LLM-Proxy specs).
- OS keyring test-run refusal at every backend (only the message + env var names verified).
- Runtime switching decision-rule details (7273-7366) beyond the default threshold.

### Counts (Credentials-Management.md)

OK ~30 groups | DIFFERS 2 (+2 minor no-issue, +1 already recorded) | MISSING 2 drafted (+ several planned/self-declared) | UNSPECIFIED 4 | CONTRADICTS 1 drafted (+1 folded, +3 status/already-recorded)

## Ledger — group g3 (ah-top-2, 2026-12-10, agents @ 0abed1535a29)

### specs/Credential-Automation.md

OK (verified in code):

- CRED-AREQ10 test-harness refusal. Both layers are present: `CredentialsConfig::storage_dir` (crates/ah-credentials/src/config.rs:523-570) and `refuse_real_credential_store_under_test_harness` in `credentials_config_for` (crates/ah-cli/src/credentials/commands.rs:1282). Markers are NEXTEST/AH_TEST_HARNESS (ah-domain-types test_harness.rs:59). The override is the exact-sentinel `_AH_ALLOW_REAL_CREDENTIAL_STORE_IN_TEST`. The residual call sites are acknowledged as CSTI1 follow-up.
- CRED-AREQ11 secret prompts go through ah-secret-prompt (vault_unlock, login `--password-stdin`, mint, enroll, passphrase_change, amp, accounts). No rpassword or other echoing secret prompt was found; the stdin read_line sites are y/N or selection prompts.
- CRED-AREQ12 passphrase change. The journal, lock and recovery are in ah-vault/src/passphrase_change.rs. `recover_interrupted_change` is called from the registry storage (storage.rs:570,725) and two_factor.rs:570.
- CRED-AREQ13 default passphrase file skipped under AH_HOME (vault_unlock.rs:262). AH_VAULT_PASSPHRASE_FILE is read through ah_vault::passphrase_from_environment.
- RefreshTokenSemantics::of: Google/agy Reusable, everything else Rotating (kind.rs:116).
- `ah credentials login` (crates/ah-cli/src/credentials/login.rs):
  - vendor base must be https, or http on loopback only;
  - `--redirect-uri` must be a loopback URI;
  - `--headless` is allowed only against a loopback vendor (`check_window_policy`);
  - the password never comes from a flag (file, stdin or AH_LOGIN_PASSWORD read through server_secrets::var);
  - Gemini refuses a password, and Gemini requires a profile;
  - `ah-credentials-login/v1` JSON with reasons login-failed / operator-login-required / second-factor-refused; exit codes 0-4.
- Copilot `copilot_requests`-only check (provider_login.rs:100,1436). Device-bound session refused by plan_migration (session.rs:320,370).
- REST routes for credentials, verify, refresh, 2fa, browser-session, reset and login-capabilities exist (ah-rest-server/src/server.rs:1749-1780, 2046-2053).

DIFFERS:

- The Implementation Status row says CRED-AREQ13 is planned (VP4), but VP4 is done and the rule is implemented → issues/2026-12-10-credential-automation-status-table-still-marks-cred-areq13-planned-though-vp4-is-done.org (low)
- The REST list gives `DELETE /api/v1/credentials/:id/2fa`; the server deletes only on `/2fa/:factor_id` → issues/2026-12-10-credential-automation-documents-delete-on-the-2fa-collection-but-the-server-deletes-per-factor.org (low)

MISSING (planned):

- `--use-persistent-memory` guest seeding: planned, Credential-Automation.milestones.org M8.
- Post-login enrollment drivers: M17. Email webhook bridge / Gmail automation: M23/M24. RemoteView non-hermetic e2e: M6. Vault crypto convergence: M22. Team memory: M10.
- Second-channel account-health page reader (☐ in Planned Changes).
- Login posture items (fingerprint stability, warmed profile, human cadence): the spec itself lists them as open work.

UNSPECIFIED:

- `storage_dir()` treats `AH_HOME=""` (set but empty) as a redirect to a relative `credentials` directory. `credentials_config_for` requires a non-empty AH_HOME, and `default_passphrase_file` treats an empty AH_HOME as set. The three disagree on what an empty AH_HOME means.

Could not check:

- Per-executor status matrix rendering in the WebUI/TUI.
- Hot-swap fill strategy / freshness ranking.
- Live Tier 2a/2b CI behaviour.
- Escalation surfaces (wayvnc/noVNC) at runtime.

### specs/Credential-Automation-Discovery.md

This is a Phase-0 research findings artifact (2026-09-08); most of it is external-provider facts that cannot be checked in the code.

OK:

- The D1/D3 verdicts match the code's classification: Codex, Claude, Grok and the rest Rotating; Gemini/agy Reusable (kind.rs RefreshTokenSemantics::of).
- D4 decision: login uses LocalDesktop/RemoteView and never screencast (CRED-AREQ5; handlers/login.rs).

DIFFERS (not drafted, trivial, in a dated research snapshot):

- The citation `crates/ah-cli/src/agent/start.rs:7400-7498, 7691-7820` for the managed-home freshness rules is stale. start.rs is now 22 408 lines; those lines hold unrelated prompt code, and freshness lives near `credential_logical_freshness` (start.rs:17057).

Could not check:

- Provider login methods and 2FA (D2), and the third-party vendored-source line citations (outside the repo).

### specs/Credential-Threat-Model.md

OK:

- Control 1: os-keychain / tpm / passkey unlock backends exist (ah-vault unlock).
- Control 3: llm-api-proxy token injection.
- Control 5: named API keys exist (ah-rest-server/src/auth/named_api_keys.rs).
- Control 12: enrollment relay (ah credentials device enroll; not deep-checked).
- Control 14: session credential sealed in the vault (ah-vault vault.rs:1474 seal/open/remove_session_credential).
- Control 15, server side: take_at_server_start, scrub_std/scrub_tokio at 30+ launch sites, with_server_only_env_vars for agent launches by the server.
- Control 16: the AWS provisioner exists (aws_provisioner_cmd.rs; its tests are named in the spec).

DIFFERS:

- **SECURITY**, control 15: a foreground `ah agent start` / `ah <agent>` (not sandboxed) does not remove AH_VAULT_PASSPHRASE or AH_VAULT_PASSPHRASE_FILE before it execs the agent. `scrub_internal_env_vars` (start.rs:4746) covers only INTERNAL_ENV_VARS, shield values and telemetry credentials, and `take_at_server_start` runs only for the daemon (`runs_the_daemon`) → issues/2026-12-10-a-foreground-ah-agent-start-hands-the-exported-vault-passphrase-to-the-agent.org (high)

MISSING:

- **SECURITY**, control 8 relay integrity: `pull` reports a remote version lower than the acknowledged one as "unchanged", and never notices an object deleted from the relay. A device that already holds the newer copy keeps it; what is missing is the detection control 8 asks for → issues/2026-12-10-vault-sync-pull-does-not-detect-a-relay-rollback-or-deletion.org (medium)

UNSPECIFIED:

- Control 9 "gate before hard credentials": TOTP enrollment (`ah credentials 2fa add`, `enroll`) runs with no check that controls 1/3/5/7 are in place. Those controls do exist in the product, so whether a runtime gate is required is a spec question. No "require user presence to release a factor" option was found (search: presence/touch id in two_factor.rs). Not drafted, because the control's wording ("available before the product enrolls") is ambiguous.

Could not check:

- Control 2 (signed builds / hardened runtime: release pipeline).
- Control 4 (YubiKey / PIV / OATH custody).
- Control 6 (TLS / listener binding not located quickly).
- Control 7 (sandbox profiles hiding the credential directories).
- Control 10 (executor recording token).
- Control 11 (display-is-disclosure).
- Control 13 envelope lifetime.

## specs/Credential-Minting-and-Sync.md (audited @ 0abed1535a29)

Counts: OK 16 (grouped) / DIFFERS 3 / MISSING 0 (+5 planned) / UNSPECIFIED 3 / CONTRADICTS 0

### OK (grouped)

- Mint refusals: `mint --encrypted` refused before minting (`crates/ah-cli/src/credentials/mint.rs:388`), re-mint into a legacy `.enc` account refused (`mint.rs:409`, `:911`), no vault: stderr says nothing was sealed and names `ah credentials init` (`mint.rs:563-573`).
- A re-add drops its entry from `pending-removals.json` (`mint.rs:933`, `vault_accounts.rs:3825`, `import_browser.rs:367`, `commands.rs:4209`).
- `--token-stdin` alias of `--from-stdin` (`commands.rs:78`); `--consent-url`/`AH_MINT_CONSENT_URL`, `--probe-url`/`AH_MINT_PROBE_BASE_URL` (`cdp_consent.rs:43,48`).
- CDP mint: browser stdio null, background networking/sync/component updates/default apps disabled, stale `DevToolsActivePort` removed (port mode), CDP methods limited to `Target.*`/`Page.*`/Runtime.evaluate/Input.dispatchMouseEvent, token shape check, `SecretToken` redaction (`cdp_mint.rs`).
- Probe: only https or loopback http, redirects not followed, `anthropic-beta: oauth-2025-04-20`, org fingerprint only (`cdp_mint.rs:1066-1130`).
- Full login: 127.0.0.1 listener (and [::1]), exactly one GET /callback with the generated state, else `UnexpectedRedirect` (`claude_full_login.rs:658-700`); endpoint overrides loopback-only (`:434-445`); no redirects (`:1390`); `WrongAccount`; launch margin 30 min default / 10 min floor; child-env drop list matches spec exactly (`:113-123`); placeholder `ah-vault-managed`; 0600/0700; `foreign-login`.
- `--consent-by person` default, `--headless` refused with it (`cdp_consent.rs:68,103`).
- Re-login limits: 15 min backoff doubling to 24 h, 3 mails/24 h, `--reset-backoff` (`claude_full_relogin.rs:152-166`); materialize refuses `~/.claude` and `$HOME` (`full_login.rs:331-345`).
- Q59/Q50 rotating tokens: `seal_after_store` returns `KeptLocal` for single-holder logins (`vault_bridge.rs:1550-1559`); push reconcile never seals rotating logins, refuses previously sealed copies and `--include-rotating` without custodian (`vault_bridge.rs:600-640`); held logins skipped and holder tombstones written.
- Device-bound (DBSC) refusal on push and pull, as a whole jar, ≤20 dropped items + summary, reported `refused` not `skipped` (`sync_policy.rs:195-245`, `vault_bridge.rs:1924,2008`).
- Hard factors: sealed per factor, `local_only` never exported, `two_factor_secret_decrypted` audit on export (`two_factor.rs:617-645`), no passphrase -> skipped, later-enrolled wins, local `local_only` never replaced (`sync_policy.rs:380-560`).
- Deletion tombstones: outcomes `tombstoned|not-synced|pending|holder-kept`, `pending-removals.json`, push skip "removed on another device" when `created <= deleted_at`, pull keeps `created > deleted_at`, resolver (`ah-vault-sync-client/src/conflict.rs:159-169`).
- Blind relay: PUT/GET/list, version starts at 1 and advances by one, `baseVersion` CAS, owner lock + per-write temp + atomic rename (409 not 500 on races), path-segment escape rejected, ciphertext stored verbatim (`ah-rest-server/src/handlers/vault_objects.rs`). Mounted only on the open server (`server.rs:3999`).
- LoginRequest sweeper for the default tenant (`ah-rest-server/src/handlers/login.rs:752-816`).

### Non-OK

- DIFFERS: CM3 "Attach" says `--remote-debugging-port=0` + `DevToolsActivePort`; on Unix the code defaults to `--remote-debugging-pipe` (port only on Windows / interactive login). Spec drift, implementation is the safer one. -> issues/2026-12-10-cdp-consent-mint-spec-describes-a-loopback-devtools-port-but-unix-uses-the-devtools-pipe.org (low)
- DIFFERS: Sync-policy row `BrowserSession (Unknown)` "refused on push and pull with a recorded DroppedItem"; `device_bound_refusal` returns nothing for an empty jar; push reports `NothingToPush`, pull materializes a no-cookie profile without any refusal. -> issues/2026-12-10-unknown-migratability-browser-profile-is-not-refused-on-push-or-pull.org (low)
- DIFFERS: § ChatGPT Sign-In item 3 marks `ah credentials mint --device-code` "☐ Proposed"; it is implemented (`crates/ah-cli/src/credentials/device_code.rs`, `mint.rs:391`) and documented in CLI/credentials.md:98. -> issues/2026-12-10-credential-minting-spec-lists-mint-device-code-as-proposed-though-it-ships.org (low)

### MISSING (planned, no issue)

- Safari scan (spec "Planned"; Planned Changes).
- Tier-1 Outlook/Yahoo/Fastmail/Proton playbooks, Tier-2 agent setup (M23 parts B/C).
- Hosted cross-org LoginRequest sweep and WebUI/TUI resume guard (M24 / CM6, in progress).
- Routing the consent notice as a fleet-attention item (spec says "open").
- Tombstone garbage collection / logical clock (spec: follow-up).

### UNSPECIFIED (no issue)

- Relay "owner" is the tenant `org_id` (`vault_objects.rs:265`), not the user: every member of an org shares one object namespace and can overwrite/replace another member's objects (ciphertext stays confidential under the UMK; integrity/availability only). Spec says "owner-scoped"/"authenticated owner" without defining owner. SECURITY-adjacent; worth a spec decision.
- `seal_after_store` decides "rotating" only if the payload can be read with the passphrases given (`vault_bridge.rs:1553-1555`, `is_ok_and`); for an encrypted-at-rest rotating entry with no registry passphrase it falls through, and after an interactive unlock `seal_account` (`vault_bridge.rs:443`, no rotating check) may seal it locally. Push still withholds such copies (Q60), so no fan-out is shown; reachable caller seen: `onboard/backend.rs:783` (None, None). SECURITY defence-in-depth gap, not verified reachable end-to-end; no issue drafted.
- Callback `state` compared with `!=` (not constant-time) (`crates/ah-credentials/src/claude_full_login.rs:688`); negligible on a one-shot loopback listener.
- Passphrases accepted as CLI arguments (`--vault-passphrase`, `--passphrase`) are visible in the process list; not specified by this spec (belongs to Credentials-Management / threat model).

### Could not check

- Behaviour against live provider pages (operator steps per spec).
- Scan guarantees and per-OS location table in detail (`browser-credentials-migration/src/scan.rs`, `locations.rs`) — only the existence of the tests named in the spec was relied on; not line-by-line verified.
- `--mint-tokens` duplicate-org logic and `import --from-browser --refresh` (not traced).
- Pull freshness order (`last_refresh` → expiry → mtime) not traced.
- Tests not run (light-work rule).

## Ledger — credentials integration group (ah-top-2, @0abed1535a29)

Issue files are under `issues/`. All paths cite `@0abed1535a29`.

### specs/Credentials-Integration-Guide.md

Counts: OK 9 · DIFFERS 4 (+ several sub-items folded into one issue) · MISSING (planned) 9 · UNSPECIFIED 1 · CONTRADICTS 0

OK (grouped)

- `ah credentials add/list` exist; credentials stored at `credentials/keys/<account>/<agent>.json`, dirs 0700, files 0600 (`crates/ah-credentials/src/storage.rs:75-77,675-682`; `vault_account/view.rs:557`).
- `[credentials] default-accounts` key exists (`crates/ah-config-types/src/credential_storage.rs:432-434`).
- `ah login --server/--enrollment/--default/--api-key-file` and `--identity-provider spiffe|files|vault|exec`, `--identity-spiffe-socket`, `--identity-cert/--identity-key`, `--identity-vault-addr/-mount/-role/-token` (`crates/ah-cli/src/login/mod.rs:89-137`, `crates/ah-cli/src/enroll/mod.rs:94-125`); `ah login service enable` (`login/enrollment.rs:87-89`).
- §3.3 "no option for AppRole or Kubernetes auth yet" — true (`enrollment_pool.rs:3917-3930`).
- §4.3 "providers it takes today are spiffe, files, vault and exec" — true (`ah-enroll-config/src/lib.rs:33-39`).
- §6.3 "`ah login` takes no trust bundle … files enrollment verifies under WebPKI" — true (`enrollment_pool.rs:3810` `PeerPolicy::WebPki`).
- `CredentialSource::parse` values env/file/imds/iam/managed-identity/instance-metadata/auto (`crates/ah-cloud-vm/src/creds.rs:46-55`) — the parser matches; but no CLI flag uses it (see DIFFERS 4).
- Exec provider default refresh 60 s (`crates/ah-identity-provider/src/exec_provider.rs:48`).
- `ah server status` exists (`crates/ah-cli/src/server/mod.rs:249`).

DIFFERS

1. a security record held until its fix lands
2. **SECURITY** §3.3 :240-252 Vault token via `--identity-vault-token` lands on argv and in plaintext in `enrollments.toml` (0640, group `ah-enroll-admin`) — contrary to Executor-Enrollment §2.3.1 "only ah-enroll can read identity material". → `2026-12-10-the-vault-identity-token-is-taken-on-argv-and-stored-in-plaintext-in-the-group-readable-enrollment-registry.org` (medium)
3. §3.3 :249 / §6.3 :634-636 / §6.4 :647 / Cross-cutting :699-703 rotation: enrollment agent `load()`s files/vault/exec once per connection, never `watch()`; Vault provider renews at 50 %, not 2/3 (`vault_provider.rs:913`). → `2026-12-10-the-enrollment-agent-never-watches-files-vault-or-exec-identities-so-the-guides-rotation-promises-do-not-hold.org` (medium)
4. Nonexistent, unmarked commands/flags/config: `ah server start --local/--bind/--tls-cert/--tls-key/--auth-mode/--api-key/--cloud/--credentials/--executor-trust-ca/--k8s-existing-*/--nomad-workload-identity/--nomad-tenant-token-secret`, `ah server stop`, `ah server reload-jwks`, `[server] mode/bind/tls-cert`, `[auth] mode/api-key-env/api-key-multi`, `[cloud.aws]` (collides with the existing `[cloud]` section), `[audit]` sinks. → `2026-12-10-the-credentials-integration-guide-presents-nonexistent-ah-server-start-flags-subcommands-and-config-sections-as-working.org` (medium)

MISSING (planned — declared in the guide itself; no milestone beyond SC20 rows in `milestones/AH-Server-Consolidation.plan.org:1791-1793`)

- §2.2 `--credentials imds` "(requires SC20 Phase 3.A)" — note: AWS IMDS resolution itself is now implemented (`aws_credentials.rs:664`), only the flag is missing (covered by DIFFERS 4).
- §3.2 OIDC/JWKS (`--oidc-issuer-url`, `--oidc-audience`, `--oidc-jwks-cache-ttl`) — "SC20 Phase 3.B"; server is HS256-only (`auth.rs:399`).
- §3.2/§3.4 RBAC policy engine (`--rbac-policy`, rbac.yaml, `ah debug rbac`, `policy_decision.event_id`) — "Phase 3.C".
- §3.5 `cloud-creds.toml`, `impersonate:`/`vault:` chain entries, `AH_AWS_CRED_CHAIN` — "SC20 Phase 3.A".
- §3.6 `crates/ah-secret-store/*` — "planned home".
- §3.8 `ah debug jwt-decode` — part of the planned OIDC path.
- §4.2 Helm chart, per-tenant SA/Role (Phase 3.D) — section says "do not work today".
- §4.3 `--identity-provider k8s-projected-token`, `--k8s-audience` — "☐ Planned". Note: the server-side description ("verifies the token against the cluster's TokenReview API") is also unimplemented — the `k8s_projected_token`/`nomad_workload_identity` methods use a generic detached-signature verifier (`enrollment/iid.rs:389-396`, `handlers/executor_enrollment.rs:1911-1970`), described in code as structural-conformance only.
- §4.5 NetworkPolicy — Helm chart (planned).

UNSPECIFIED

- §5.2 says the server needs `--nomad-workload-identity` to accept `nomad_workload_identity` proofs; in code the method is always routed (`handlers/executor_enrollment.rs:1468`), gated only by the verifier's trusted-signer table. Which config enables/forbids it is not stated anywhere I found.

Could not check

- Vendor behaviour (Okta/Vault/Nomad/K8s) in troubleshooting bullets; whether `nix profile install nixpkgs#agent-harbor` resolves.

### specs/Credentials-Integration-Audit.md

Counts: OK 16 · DIFFERS 1 issue (7 stale claims) · MISSING 0 · UNSPECIFIED 1 · CONTRADICTS 0

OK (claims still accurate)

- §1.1 trait, `TlsMaterials`, `PeerPolicy` (SpiffeId/SanAllowlist/WebPki), spiffe/vault feature gating, exec provider, rotation.rs.
- §1.2 `IdentityProviderKind` {Spiffe, Files, Vault, Exec} (`ah-enroll-config/src/lib.rs:33-39`).
- §1.3 production dispatch of all four kinds (`enrollment_pool.rs:3798-3998`); ah-cli enables `spiffe`,`vault` (`crates/ah-cli/Cargo.toml:540`).
- §1.4 `SvidIssuer`, `with_svid_issuer` (now `enrollment/mod.rs:185`, cite says 120).
- §1.5 `BootstrapTokenIssuer` HS256, pickup TTL const, iid.rs.
- §2.1 HS256 only; no JWKS; unauthenticated path allowlist (now in both `auth.rs:610-615` and `tenant.rs:636-647`).
- §2.3 SDK task-scoped tokens (`sdk_auth.rs:733`).
- §2.4 mock-control routes — registered only when mock deps set `mock_control_state` (`server.rs:4258`), not via a `mock-server` feature; production deps set `None` (`dependencies.rs:6466`). Mechanism differs, conclusion holds.
- §3.2 chat RBAC; §3.4 no generic per-route RBAC engine.
- §4 table: only AWS implements `CloudCredentials` (`aws.rs:126`); other adapters take raw tokens.
- §5.1/§5.2 K8s/KubeVirt `danger_accept_invalid_certs(true)` (now `kubernetes.rs:114`, `kubevirt.rs:159`), no SA/Role/NetworkPolicy provisioning; §5.3 Nomad token only.
- §6 Vault PKI wired; no external secret stores.
- §7.1 event types exist (`ah-local-db/src/models.rs:7769`, cite says 2136); §7.2 `SecurityAuditLogger`; §7.4 no audit.log file; §7.5 no background pruning (`delete_older_than` only via manual `ah agent audit` prune, `crates/ah-cli/src/agent/audit.rs:417`).

DIFFERS (one issue) → `2026-12-10-the-credentials-integration-audit-records-fixed-gaps-as-open-and-names-an-unwired-middleware-as-the-sole-authn-path.org` (low)

- §2.1 `auth_middleware` called the sole authn middleware; it is not wired in production (only `tests/remote_auth_regressions.rs`); authn is in `tenant_middleware`.
- §2.1/§8 "No startup WARN" — `log_startup_summary` warns (`auth.rs:259-283`, `server.rs:1214`); SC20 row shipped.
- §7.3/§8 "authn path does not emit" — `tenant_middleware` emits `ah_audit` auth_success/auth_failure tracing events; some handlers write AuthzFailure rows.
- §4 obs. 2 AWS IMDS stub — now a real IMDS fetch.
- §3.3 "no handler reads roles" — `grantee_resolver::authority_from_roles` does.
- §2.4 voice transcription "not tenant-gated" — under the tenant layer now.
- Minor: claim name `org_id` not `tenant_id`; Files provider is notify-based not polling; no `--credentials` flag exists; many stale line cites.

Also stale, not part of this issue: §6 says `ah credentials` uses AES-256-GCM + Argon2id. New envelopes are sealed with XChaCha20-Poly1305 (`crates/ah-credentials/src/crypto.rs:144-190`), and AES-256-GCM is only read back for version-1 envelopes. Already recorded by ah-cli-a: issues/2026-12-10-ah-credentials-encrypt-is-specified-as-aes-256-gcm-but-seals-xchacha20-poly1305.org.

UNSPECIFIED

- `crates/ah-rest-server/tests/remote_auth_regressions.rs` exercises the unwired `auth::auth_middleware`, so its regressions do not cover the production tenant-middleware auth path (no spec states which middleware the auth regressions must target). No issue drafted.

Could not check

- Whether OIDC is promised in REST-Service/API.md (cross-spec; other audit).

### specs/Connector-Credential-Matrix.md

Counts: OK 2 · DIFFERS 0 · MISSING 0 · UNSPECIFIED 0 · CONTRADICTS 1

OK

- Level tallies (:127-131) match the table: 17 services 4/5/5/3; built-in 14 → 4/5/4/1, 13 Path B / 1 Path V.
- Level definitions match Negotiated-Access-Standard.md N0–N3 (:113-124).

CONTRADICTS

- Path V for sub-N3 vendors with real minting: Matrix :103-105 and NAS :154 say Path B only; NAS :217-219 says such vendors use Path V; Matrix :125 GCP row says both. → `2026-12-10-the-connector-credential-matrix-and-the-negotiated-access-standard-disagree-whether-a-non-n3-vendor-with-real-minting-takes-path-v.org` (low)

Could not check

- Every vendor cell (research from vendor docs; the spec itself says re-verify before use). No code encodes levels or paths (`rg -i 'Path V|nas_level' crates/` → nothing), so there is no implementation to compare.

## Ledger — group g4 (ah-top-2, 2026-12-10, @0abed1535a29)

### specs/Cloud-Setup-Mixins.md

- EXTRAS parsing: separators `, ; + | space`, dedupe, validation list (`extras_installer.rb` parse_extras/validate_components!) — OK
- `NIX=1` legacy mapped to `nix` (cli.rb install_extras) — OK (routing); but install itself fails (see below)
- Rake dependency order direnv/cachix -> nix (legacy/ruby/Rakefile.extras) — OK
- `--clean` removes `.install-markers` — OK
- Component install (nix/direnv/cachix) via `install/install-<component>` — MISSING: scripts deleted in 0d89a6852; every component raises "Install script not found" -> issues/2026-12-10-extras-installer-fails-for-every-component-because-the-install-scripts-were-deleted.org (medium)
- "All install scripts use mock output" — MISSING (no scripts; folded into the above issue)
- `rake -f Rakefile.extras` / Files list `Rakefile.extras`, `lib/...` paths — DIFFERS (trivial, doc-only): actual locations are `legacy/ruby/Rakefile.extras`, `legacy/ruby/lib/...`; `ruby -Ilib bin/install-extras` works only because bin/install-extras uses require_relative. Folded, no separate issue.
- "Testing: `just test`" — DIFFERS (trivial): Ruby suite runs under `just legacy-test` (Justfile:3316). Folded.
- UNSPECIFIED / SECURITY (low): `common-pre-setup` writes its post-install script into a fixed shared temporary directory that the code never creates (only setup-tests/Dockerfile does), and then sources it. Without the directory the write fails; on a host shared with other users the staging location is unsafe. Cloud setup containers are normally single-user, hence low. No issue drafted (UNSPECIFIED).

### specs/Cloud-VM-Adapter-Protocol.md

Implementation: crates/ah-cloud-adapter-proto (wire types + battery), crates/ah-cloud-adapter-noop (reference adapter), crates/ah-vm-lifecycle (CV14). Per-adapter binaries are Phase 3 (milestones/Cloud-VM-Adapters.status.md "Phase 3", not started).

- 13 canonical ops, `op` discriminator, unknown op -> protocol_error/exit 4, ok/err exclusivity, exit-code mapping 1/2/3/4 (error.rs ErrorCode::exit_code) — OK
- version op shape, probe + accepted_auth_kinds, Locality, Auth kinds, CostReport, TTL enums, NetworkSpec, DiskSpec — OK (round-trip tests)
- §3.2.4 idempotency_key / provider_client_token / owner_nonce / canonical tags / vm_lifecycle state machine — MISSING (planned: Cloud-VM-Adapter-Protocol.milestones.org M0; current code uses `ah-attempt-id` tag, ah-vm-lifecycle/src/lib.rs:72)
- §3.2.3 BootstrapPayload/SecondStageDescriptor in proto battery — MISSING (planned: M1)
- §3.3 owner_nonce group-destroy guard, DestroyPlan, plan_destroy; error codes owner_nonce_mismatch / idempotency_conflict absent from ErrorCode — MISSING (planned: M0/M2)
- §3.10 watch_events stream_ready/stop/stream_end frames, cursor/sequence (noop emits an Event with kind StreamEnd) — MISSING (planned: M4)
- §3.8.1 ConsistencyLevel on snapshot/restore responses — MISSING (planned: M6)
- §4.1 `bootstrap_*` capability bits not in `Capabilities` (live only on ah-cloud-bootstrap renderer caps) — MISSING (planned: M10 / Bootstrap-Wire BI1 follow-up)
- §12 discovery (AH_CLOUD_ADAPTER_DIR, libexec, PATH, manifest.json) — MISSING (planned: Phase 3 discovery layer; ah-vm-lifecycle/src/lib.rs:42 "not the runtime adapter discovery layer")
- §12.1 pinned/signed adapter trust (SECURITY) — MISSING (planned: M5)
- §1 "Adapters MUST reject requests whose protocol_version is unknown ... protocol_version_unsupported + details.max_version" and §3.2 response `request_id` "echoed from request" — DIFFERS (low): reference adapter ah-cloud-adapter-noop/src/main.rs:62-65 dispatches without checking protocol_version and always writes request_id None; battery has no negative version test. -> issues/2026-12-10-cloud-adapter-reference-and-proto-ignore-protocol-version-request-id-and-vendor-error-codes.org
- §5 "Adapters MAY add `vendor_<provider>_*` codes; daemons treat unknown codes as `internal_error`" — DIFFERS (low): ErrorCode (error.rs:24) is a closed serde enum with no catch-all, so a response carrying a `vendor_aws_*` code fails to deserialize as a whole Response. Folded into the same issue.
- CONTRADICTS (trivial, spec-internal): §3 "Twelve ops are mandatory" vs §3.1 "13 mandatory ops"; §10 error `not_supported_for_existing_vm` (also in ErrorCode) is absent from the §5.1 canonical table; §8 links `#9-bootstrap-lifecycle-and-handoff-to-ah-agent` while §3.2.4 links `#9-bootstrap-lifecycle-and-handoff-to-the-enrollment-agent-daemon` (one anchor is dead). No issue (doc nits).

### specs/Cloud-VM-Bootstrap-Wire.md

Implementation: crates/ah-cloud-bootstrap (renderers, pickup_client), crates/ah-cli/src/server/bootstrap_from_carrier.rs (in-guest oneshot), crates/ah-cli/src/server/enrollment_pool.rs (enrollment daemon), crates/ah-rest-server handlers/executor_enrollment.rs + ah-local-db enrollment.rs (pickup), crates/ah-cloud-vm (AWS). Plan: milestones/Cloud-VM-Bootstrap-Wire.plan.org BI1-BI5 completed, BI6 planned.

- §5 pickup endpoint `POST /api/v1/executors/bootstrap-pickup/{vm_id}`, 401 token_expired / 409 token_already_used / 404 vm_unknown, single use, constant-time compare, 5-min TTL (DEFAULT_PICKUP_TOKEN_TTL_SECS) — OK
- §5 "rate-limited per vm_id and per source IP" — SECURITY DIFFERS: only the generic limiter, keyed on client-supplied X-Forwarded-For and skipped when absent; already recorded: issues/2026-10-16-the-front-door-rate-limit-trusts-a-client-supplied-x-forwarded-for.org (no per-vm_id bucket either; noted, not separately drafted)
- §5 pickup client pins TLS leaf — SECURITY DIFFERS: handshake signatures not verified; already recorded: issues/2026-11-23-the-second-stage-pickup-pin-does-not-verify-handshake-signatures.org
- §2 "in-guest enroller validates the server cert against this pin BEFORE sending the enrollment token" — SECURITY DIFFERS (high): redeem_bootstrap_jwt never reads the pin; -> issues/2026-12-10-the-in-guest-enrollment-sends-its-token-without-checking-the-server-tls-pin.org
- §3 AWS in-band only, 8 KiB rendered limit, refused before any EC2 call — OK (crates/ah-cloud-vm/tests/aws_in_band_payload_limit.rs)
- §6 bootstrap-leak CI smoke test on every base-image CI run — MISSING (planned: Cloud-VM-Bootstrap-Wire.plan.org BI6 per-cloud smoke tests, planned)
- §7 capability bits live on ah-cloud-bootstrap renderer caps (scalar bootstrap_carrier + bootstrap_max_user_data_bytes), not the §4.1 `bootstrap_carriers` array — MISSING (planned: Cloud-VM-Adapter-Protocol.milestones.org M10)
- §4 bootstrap.done marker keyed by {instance_id, ah_owner_nonce}, §4.1 identity scrub — MISSING (planned: Cloud-VM-Adapter-Protocol.milestones.org M7/M10)
- §11 ExecutionPrincipalContext epoch threading — MISSING (planned: M3)
- §6.4 sshd hardening (PasswordAuthentication/ChallengeResponse/PermitRootLogin no) — OK for the AWS session image (infra/packer/scripts/harden-ssh.sh); `PermitUserEnvironment no` not set explicitly (OpenSSH default is no) — OK-ish, no issue.
- IMDS firewall scripts exist (scripts/install-imds-firewall.sh/.ps1, BI3) — OK by presence; Base-Images §3.0 says not yet in the AWS session image (spec-acknowledged).
- Could not check: in-image behaviour of the metacraft ah-vm-image-templates images (external repo).

### specs/Cloud-VM-Base-Images.md

(CV15 docs-only; publishing pipeline is Phase 3)

- §1 naming `agent-harbor-base-<arch>-<version>`, §1.1 family lookup (stable default, numeric version compare, creationDate then id tie-break, candidate list on failure) — OK (crates/ah-cloud-vm/src/aws_images.rs newest_first / lookup_base_image_at, with tests)
- §2.3 deprecated image still launchable when pinned; unpinned lookup skips deprecated — OK (aws_images.rs mismatch/deprecated_reason)
- §3.0 AWS session image tags Name/ah-name/ah-arch/ah-channel/ah-version, `extra_tags` cannot override Name/`ah-*` — OK (infra/packer/aws-session-base.pkr.hcl:127, 203-207)
- §3.0 Agent CLIs: OpenCode 1.18.31 pin equals nix/agent-versions.nix entry; install-agents.sh HTTPS + sha256-before-unpack — OK (pins match; script present with tests tests/packer-session-image/test_install_agents.py)
- §3 admin password unset / PasswordAuthentication no — OK (harden-ssh.sh)
- §2.4 retention runner `--retention-sweep`, §7 `scripts/cloud-publish/<cloud>.sh`, §6 GHCR OCI fallback publishing — MISSING (planned: Cloud-VM-Adapters.status.md CV15 "Phase 3 per-adapter milestones (CV16+) will implement scripts/cloud-publish/<cloud>.sh")
- §1 "Adapters MUST surface ... cloud-native id ... stored in recordings_index" — UNSPECIFIED/unclear: no `recordings_index` storage of AMI id found; Phase 3 adapters. Not drafted.
- Could not check: metacraft/ah-vm-image-templates contents (external).
- (added under Bootstrap-Wire) §3 AWS row "IMDSv2 token required (set as instance metadata option)" — SECURITY DIFFERS (medium): HttpTokens sent only when require-imdsv2 configured; AWS PlatformSpec claims not leakable -> issues/2026-12-10-aws-session-launches-leave-imdsv1-enabled-unless-require-imdsv2-is-configured.org

### specs/Cloud-VM-Adapters.md

- CVA-AREQ1/2/3: named tests exist (executor/tests/mod.rs:17649, nsp10_cloud_image_route.rs:894/1041, nsp10_plain_ami_fallback.rs:1122/1445) — OK (not run)
- Credentials chain (env, profile, credential_process 60 s, export-credentials, IMDSv2 1 s, region order, us-east-1 default, 5-min refresh margin) — OK (aws_credentials.rs constants/docs + awp1 tests)
- Launch parameters table, key validation — OK (aws.rs AwsLaunchOptions/launch_parameters); `require-imdsv2` default — see SECURITY issue above
- Base image lookup — OK (see Base-Images)
- Guest callbacks: public-address substitution, launch refused without pin — OK (nsp9_cloud_callbacks.rs); "guest checks the server against the pin before it sends its enrollment token" — SECURITY DIFFERS -> issues/2026-12-10-the-in-guest-enrollment-sends-its-token-without-checking-the-server-tls-pin.org
- Crash-safe lifecycle: cloud-native TTL or independent reaper, fail closed on paid cloud — AWS: dead-man in user data + InstanceInitiatedShutdownBehavior=terminate (contract); generic rule MISSING (planned: Cloud-VM-Adapter-Protocol.milestones.org M9)
- External-executable discovery by name on PATH (Architecture) — MISSING (planned: Phase 3)

### specs/Cloud-VM-AWS-Account-Contract.md

(AWP1-AWP4 completed, AWP5 in progress, AWP6 proof run planned)

- AWC-AREQ2 minted 1-hour STS session named after the session, session policy narrowing to run tag — OK (aws_session.rs session_policy, RoleSessionName ah-<session>); sources vault-static-key / roles-anywhere / profile / web-identity / ambient — OK (aws_credentials, aws_roles_anywhere, awp1 tests)
- AWC-AREQ3 guest instance profile PassRole — DIFFERS (medium): session policy lacks iam:PassRole -> issues/2026-12-10-aws-minted-session-policy-omits-iam-passrole-so-guest-instance-profile-launches-are-denied.org
- AWC-AREQ4 tags at create (TagSpecifications) — OK (aws_tags.rs, awp2_tags tests)
- AWC-AREQ5 L1 teardown + ledger, L2 dead-man + InstanceInitiatedShutdownBehavior=terminate + DeleteOnTermination, L5 limits (instances 4 / vcpus 8 / volume-gib 100 / max_deadline) — OK (aws_teardown/aws_ledger/aws_limits + awp2 tests); L3 reaper / L4 budget — OK (contrib/terraform/aws-session-provisioning)
- AWC-AREQ6 doctor gate 7-day max age, override by name, set only for real launches — OK (aws_doctor_gate.rs, set at agent/cloud_vm_session_launcher.rs:1544)
- AWC-AREQ7 `ah cloud aws audit|reap` — OK (crates/ah-cli/src/cloud/aws.rs; CLI/cloud-aws.md audited elsewhere)
- AWC-AREQ8 reference module in repo — OK (contrib/terraform/aws-session-provisioning); applied deployment — MISSING (planned: AWP5 in_progress)
- AWC-AREQ10 proof run — MISSING (planned: AWP6)
- UNSPECIFIED: session_policy hard-codes the `arn:aws:` partition in ReferenceUntaggable (aws_session.rs ~633), so GovCloud/China partitions would be denied; contract does not say which partitions are supported.

### Could not check

- Behaviour of images built in the external metacraft/ah-vm-image-templates repo (IMDS firewall install, bootstrap-leak smoke test, sshd config of non-AWS images).
- Real-AWS behaviour (IAM evaluation of the session policy is inferred from AWS documentation, not run).
- No tests were run (brief: no builds/tests); the AREQ "Observed" tests were confirmed to exist by name only.
- Cloud-VM-Adapters.md §§ "Targets without a session image" / "Running a session on a plain base instance" (lines 735-1075) were only skimmed for normative wording; the NSP10 test suites cover them and no defect was confirmed.
- Cloud-VM-Bootstrap-Wire.md §9 Phase 2/3 details (SVID rotation, presence) and §10-§11 beyond milestone mapping.

### Counts (OK / DIFFERS / MISSING / UNSPECIFIED / CONTRADICTS)

- Cloud-Setup-Mixins.md: 4 / 2 (trivial, folded) / 1 / 1 (SECURITY low) / 0
- Cloud-VM-Adapter-Protocol.md: 2 groups / 2 (1 issue) / 8 (all planned M0-M10, Phase 3) / 0 / 3 (trivial)
- Cloud-VM-Bootstrap-Wire.md: 4 / 4 (2 already recorded, 2 drafted, all SECURITY) / 4 (planned) / 0 / 0
- Cloud-VM-Base-Images.md: 5 / 0 / 1 (planned) / 1 / 0
- Cloud-VM-Adapters.md: 5 / 1 (same pin issue) / 2 (planned) / 0 / 0
- Cloud-VM-AWS-Account-Contract.md: 7 / 1 / 2 (planned) / 1 / 0

## Ledger — group g5 (audit ah-top-2, 2026-12-10, @0abed1535a29)

### specs/Coordinator-Agent.md

Spec is declared **Superseded (2026-10-21)**; the `coordinator` practice "is not built" (line 8-16, 210-220).

- Coordinator persistent agent / `@coordinator` / practice / activity-index / feed batching — MISSING (planned/superseded: spec says not built; superseded by Manager-Agent fleet manager, Superseded-Models #11). No issue.
- Auditor rename (`ah-lib/roles/auditor/`, `[prompts.roles.auditor]`) — OK (dir exists; EP3 fixtures reference roles/auditor).
- Descriptive statement that `coordinator` sub-session label is still accepted (SUB_SESSION_ROLES `crates/ah-rest-api-contract/src/workflow.rs:86-94`, `ah-lib/loops/milestone-execution.ts:706`, `crates/ah-cli/src/review/resolver.rs:207`, proxy role detection `crates/llm-api-proxy/src/scenario/mod.rs:3037`) — OK (spec accurately describes current state).
- Retirement of the `coordinator` label "before the coordinator role gets a prompt" — conditional future; no `ah-lib/roles/coordinator/` exists, so precondition not met. Not a defect.
- `ah review` coordinator branch / `ManagedLaunchCoordinator` naming — OK.

Counts: OK 4, MISSING 0 (1 planned/superseded), DIFFERS 0, UNSPECIFIED 0, CONTRADICTS 0.

### specs/Cross-Agent-Messaging.md

Code: `crates/ah-cli/src/agent/command.rs` (MessageArgs), `crates/ah-rest-server/src/handlers/suggestions.rs` (post_session_message), `crates/ah-rest-server/src/cross_agent_human.rs` (handle_cross_agent_request), `crates/ah-rest-server/src/cross_agent_directory.rs`, `crates/ah-rest-api-contract/src/cross_agent_messaging.rs`.

OK:

- CLI `ah agent command message <recipient> --message [--await] [--category] [--advisory]` — OK (command.rs:303-330).
- Recipient descriptor forms (capability `k=v`, responsibility label, `role:`, `id:`) — OK (parse_recipient).
- Agent delivery attributed via deliver_as / deliver_to_session_from_session; untrusted framing across trust boundary — OK.
- Human delivery via Notification Routing, reply returns as attributed ChannelParticipant; `--await` parks with timeout + autonomy fallback (human path) — OK (dispatch_human).
- Under-granted category -> not delivered (hold) — OK as far as "not silently sent".
- Grants from server GranteeResolver, not headers — OK.
- Per-message fan-out cap (MAX_FANOUT=16) — OK (exists).
- Preamble in `ah-lib/roles/fragments/session-capabilities*.md` — OK.

Non-OK:

- Selector scope across org + first of several matches sent — DIFFERS, already recorded: issues/2026-12-05-cross-agent-selectors-resolve-across-the-organization-and-send-to-the-first-of-several-matches.org (spec status note line 152).
- Per-session budget never drawn down; chain allowance missing — MISSING, already recorded: issues/2026-12-05-cross-agent-sends-never-draw-down-a-budget-so-neither-one-session-nor-a-chain-of-sessions-is-bounded.org
- Human recipient (HoldForApproval HumanRecipient / Advisory) dispatched straight to the person; no approval queue, no Manager mediation, no grant needed — DIFFERS (high): 2026-12-10-cross-agent-message-to-a-human-skips-the-approval-gate-and-manager-mediation.org
- Held outbound sends (under-granted, advisory, production-owner agent) neither recorded nor routed; no audit records server-side — MISSING (medium): 2026-12-10-held-cross-agent-sends-are-neither-recorded-nor-routed-to-an-approver.org
- `--await` to an agent recipient does not park; returns immediately — DIFFERS (medium): 2026-12-10-agent-command-message-await-to-an-agent-recipient-does-not-park.org

UNSPECIFIED:

- Await timeout for human replies is a fixed 30 s (`DEFAULT_AWAIT_SECS`, cross_agent_human.rs:182); spec gives no default.
- Autonomy level for timeout fallback taken from client header `x-ah-autonomy` (defaults Medium).
- OSS without notification store: human send answers 202 decision "deliver" while nothing is routed (cross_agent_human.rs:605-620).
- Messages to the parent session bypass the server (supervisor_message socket path in MessageArgs::run).

Could not check:

- Programmatic-mode SDK method (Task-Orchestration-SDK binding for messaging) — no obvious binding found by grep; not investigated further.
- Standing-agent responsibility registration (Delegated-Agent purpose / Scheduled-Task owner) — milestone says standing-agent leg left empty; configured responsibilities exist via session_handles::ResponsibilityContext; not traced.

Counts: OK 8, DIFFERS 3 (1 already recorded), MISSING 2 (1 already recorded), UNSPECIFIED 4, CONTRADICTS 0.

### specs/Communication-Channels.md

Code: `crates/ah-core/src/communication.rs`, `crates/ah-core/src/status_reporter.rs`, `crates/ah-rest-server/src/inbound_email/*`, `crates/ah-config-types/src/inbound_email.rs`, `crates/ah-rest-server/src/feedback_channels.rs`, `crates/ah-rest-server/src/email_agent_threads.rs` et al., `crates/ah-cli/src/{manager.rs,notify_cmd.rs}`.

OK (grouped):

- ChannelCapabilities fields (rich_content, file_attachments, real_time, threading, annotation, interactive_html, variant_comparison, inline_reply) and `builtin_channel_capabilities` table for CLI/WebUI/REST/Launcher/Tray — OK (communication.rs:38-62, 132-185); matches the spec table.
- Inbound email limits and defaults: max-message-bytes 25 MiB, signature window 300 s, adapter-requests-per-minute 3000, max-login-mailboxes-per-user 50 (ah-config-types inbound_email.rs:62-95); X-AH-Envelope-To 1-50, ≤254 octets (envelope.rs:39-43); adapter secret 32-512 (keyring.rs:37-39); nonce store with claim/mark_accepted/release (nonce.rs). The test vector is asserted in tests/inbound_email_api.rs (per the spec, not run).
- EML-AREQ1-3 — OK: implemented by milestones/2026-11-12-Agent-Driven-Acquisition-Gaps AQ1/AQ3/AQ5 (completed); tests in crates/ah-rest-server/tests/email_agent_threads.rs.
- Channel Symmetry delivery state machine constants: lease 600 s, grace 30 s, sweep 30 s, retry 60 s, retraction max 12 attempts with doubling delay (feedback_channels.rs:460-499); a request with no origin is refused with 400 (`handlers/feedback*.rs`:2066-2072).
- `ah manager join/channels/leave` exist (manager.rs).

Non-OK:

- ChannelRouter routing algorithm (preferences, category, primary/fallback, low→queue) is not implemented, and nothing parses the `[communication]`, `[communication.preferences]`, `[communication.routing]` or `[communication.channels.*]` TOML — MISSING (medium): 2026-12-10-channel-router-ignores-routing-preferences-and-the-communication-toml-is-never-read.org
- `ah channels list|test|preferences|history` and `ah notify "<text>" --channel --urgency` do not exist; `crates/ah-core/src/channels/mod.rs` layout does not exist — MISSING (low): 2026-12-10-ah-channels-commands-and-ah-notify-message-do-not-exist.org
- Quiet hours are never applied (`[communication.quiet_hours]`): claimed by audit session ah-top-6b, whose record has not landed. Not drafted here.
- `POST /api/v1/notification-routes/import-toml` (referenced at line 1001) is missing: claimed by audit session ah-top-6b (with the sink-registry route-test endpoint), whose record has not landed. Not drafted here.
- § Channel Registration: `ah manager join slack --webhook-url ... / email --smtp-host ...`. The spec says credentials are stored in the workspace's `.ah/` directory, but the code POSTs to `/api/v1/manager/channels`, which stores them in the server database. DIFFERS (low). Not drafted separately: audit session ah-cli-b has already claimed the `ah manager join` form conflict between this spec and specs/CLI/manager.md; its record has not landed. That claim's text does not mention the storage location, so ah-cli-b may need to add it.
- The § Correspondence with outside parties motivation (lines 810-814) still says the "Email Channel has no agent dispatch yet ... today a seller can neither receive an agent's message nor answer it". AQ1/AQ3 are completed, so this is stale. CONTRADICTS (trivial, within the spec). Not drafted, because it is historical motivation prose.

UNSPECIFIED:

- `ChannelCapabilities` has `#[serde(default)]` only on the four newer fields. `rich_content`, `real_time`, `threading` and `file_attachments` are required on deserialization, while the spec says "every capability defaults to false".
- The Rust `Urgency` is Low/Normal/High/Critical, while the spec's TypeScript has low/medium/high/critical (naming only).

Could not check:

- The inbound-email verification order, DKIM/DMARC alignment, and the IMAP/relay specifics line by line (heavily tested in-tree; spot-checked constants only).
- The Voice memo / rough notes flow (`ah voice memo`, `[voice.memo]`, `[voice.notes]`), which belongs to the Voice specs and other audit groups.
- The hand-off relay to another AH server (§ Remote sessions), which was not traced.

Counts: OK 5 (grouped areas), DIFFERS 1 (folded into ah-cli-b claim), MISSING 4 (2 drafted, 2 claimed by ah-top-6b), UNSPECIFIED 2, CONTRADICTS 1 (trivial, not drafted).

### specs/Chat-History-Sync-State.md

Status header: ✓ Implemented (HBR6, HBR7, HBR8); planned: §10 live checks (questions 1, 4, 12) and the operator's one-time migration (HBR8, specs/Chat-History-Account-Key-Migration.md). §6.5 re-attribution dropped.
Code: `crates/ah-local-db/src/chat_history.rs`, `crates/ah-local-db/src/chat_history/{sync,status}.rs`, `crates/ah-cli/src/chat_history_{cmd,sync,status}.rs`, crates/ah-config-types/src/ask.rs, electron-app/src/main/browser-automation/chat-history/backfill.ts, electron-app/src/main/automation-rpc.ts.

OK (spot-checked against code, grouped):

- §4.1/§4.1.2 account id per provider and its validation: ChatGPT `user-`+24 alnum (backfill.ts:872), Claude account.uuid from /api/bootstrap (backfill.ts:966-996), Gemini S06Grb 16-25 digits + SNlM0e + W3Yyqf/qDCSke confirmation + oPEP7c/label email agreement (backfill.ts:1006-1081), Grok session.userId + x-userid cookie check; -32007 AccountIdUnavailable with data.check names incl. account-id-request-throttled; account-changed sweep reason (chat_history_sync.rs:304-312).
- §4.1.3 email label: lowercased (sync.rs:269), chat_accounts.email/email_reported_at update and one plaintext UPDATE of chat_sessions.account_email (sync.rs:868, 1943-1993).
- §4.1.4 archive accounts: CHECK constraint on chat_accounts (sync.rs:160-171) verbatim; status renders `<label> (archived)` / `archived account <n>` and excludes them from attention (chat_history_status.rs:377-386, 542-558).
- §4.2 tables (chat_sync_conversations, chat_sync_listings, chat_sync_accounts, chat_sync_account_throttle, chat_accounts, chat_session_aliases); idx_chat_sessions_provider_conv removed and idx_chat_sessions_account_conv created (chat_history.rs:1589, 1647); envelope AAD `AH/chat-history/envelope/v1|p|key|id` and HKDF info (sync.rs:273, 2100-2106).
- §4.2 throttle state: pre-start check of profile window and last_account_key window, --ignore-throttle (chat_history_sync.rs:381; chat_history_cmd.rs:1407-1483).
- §4.4 invariants 1 and 4: upsert_session refuses provider chat sessions without account key; one-transaction write (chat_history.rs:1764; sync.rs:588, 1215, 1314).
- §5.5 body fetch: MAX_READ_ATTEMPTS=5, backoff min(30 d, 1 h × 4^(n−1)), retryable 15 min (sync.rs:66-72, 1930-1934); --limit default 200 (chat_history_cmd.rs:98); --force, --retry-unreadable, --full-listing flags.
- §5.6.1 / §7 config keys `[ask] backfill-unversioned-refresh-days` (30) and `backfill-full-listing-interval-days` (7) in ask.rs and Configuration.md:1727-1756.
- §5.7 RPC: backfillThreads removed from the host (automation-rpc.test.ts:3971-4002 asserts it is no method).
- §7 sweep JSON counts (listedCount, listingComplete, earlyStop, newCount, staleCount, emptyCount) present (chat_history_cmd.rs:565-570); §7.1 status columns incl. last_account_key.

Non-OK:

- §10 live checks of questions 1, 4, 12 — MISSING (planned: status header; HBR8 in milestones/2026-10-18-History-Backfill-Robustness.milestones.org). No issue.
- One-time operator migration — MISSING (planned: HBR8; specified in Chat-History-Account-Key-Migration.md). No issue.
- Related open issues found in issues/ (not re-drafted): 2026-11-30-the-sds3-duplicate-merge-commits-the-losers-deletion-before-the-move-of-its-sync-row-and-alias.org (§6.3 merge atomicity), 2026-10-21-chat-history-import-never-refreshes-the-fts-snapshot-so-status-reports-the-pre-import-count.org (status counts).

UNSPECIFIED:

- None noted beyond what the spec's own review notes record.

Could not check (spec is ~2250 lines; audit spot-checked the normative/security parts):

- §5.2 early-stop/watermark arithmetic (W − δ), §5.3 order/shift checks, §5.4 scan-generation continuation and gone_at marking — not traced line by line.
- §6.2 seeding and §6.3 duplicate merge beyond the open issue above.
- Exact text output of status (delegated by §7.1 to specs/CLI/chat-history.md).
- Live-provider behaviour (by nature).

Counts: OK 11 (grouped), DIFFERS 0, MISSING 0 (2 planned), UNSPECIFIED 0, CONTRADICTS 0. No issues drafted.

### specs/Chat-History-Account-Key-Migration.md

Status in spec: "☐ Planned (HBR8; its rehearsal, §11, is implemented ... the operator run is not done)". Milestone HBR8 (milestones/2026-10-18-History-Backfill-Robustness.milestones.org:828) `in_progress`; operator run and retirement listed as outstanding (lines 971-973). The procedure is a one-off operator script embedded in the spec (§11), not product code.

OK (grouped):

- §11 rehearsal exists and extracts the script verbatim from the spec: `crates/ah-cli/tests/chat_history_account_key_migration_e2e.rs:78` (migrate_script) and `:828` (e2e_account_key_migration_procedure_migrates_a_store_written_by_ah); schema parity test `:388` (e2e_account_key_migration_schema_matches_a_new_store) covers §8.1 "migrated schema is the schema HBR8 creates".
- §1 "HBR8 carries no code for email: keys": `is_valid_account_key` / `is_archived_account_key` (`crates/ah-local-db/src/chat_history/sync.rs:250-266`) accept only `id:<shape>` and `archived:<n>`; `email:` keys rejected (tests sync.rs:3343, chat_history.rs:4437).
- Archive key grammar (`archived:[1-9][0-9]*`, ≤15 chars) consistent between script (line 75 of the sh block) and store.
- Script's product dependencies exist with the flags/fields used: `ah browser eval --profile --url --js --timeout --json` (`crates/ah-cli/src/browser.rs:694` EvalArgs; JSON envelope has `instance_id` and `result.value` via with_payload_fields), `ah browser instance kill`, `ah desktop login-session`, `ah browser-profiles import-cookies`, `ah chat-history backfill --full-listing`, `export --to-device`, `status --json` fields `mergedDuplicates.*.rowsRemoved` / `conflictingAccountGroups`, reasons `account-id-unavailable`, `unsupported-version`, `account-conflict`.
- §2 `--profiles-dir` default `$AGENT_BROWSER_PROFILES_DIR` else `~/.local/share/agent-browser-profiles` (XDG) matches `crates/agent-browser-profiles/src/lib.rs:46,586`.
- §3/§8 safety properties in the script: `-bail`, `BEGIN IMMEDIATE`, `PRAGMA foreign_keys = OFF`, backup refuses existing `--out` and quotes, umask 077 / 0600 files, row-count comparison after `.backup`.

Planned (not defects):

- Operator migration run (§3 steps 1-12), live id probe, §9 verification — MISSING (planned: HBR8, milestones/2026-10-18-History-Backfill-Robustness.milestones.org:971).
- §10 retirement (status → Retired, rehearsal test removed) — MISSING (planned: HBR8 :973).

DIFFERS / MISSING / CONTRADICTS: none found.

UNSPECIFIED: none of note.

Could not check:

- Whether the rehearsal test actually passes at 0abed1535a29 (no test runs allowed); milestone claims passing.
- `probe`/`list` page JS against real providers (spec itself says never run against a provider).
- Detailed SQL of `apply` versus every §8 bullet line by line (covered by the rehearsal's assertions per milestone :905; not re-derived).

Counts: OK 6, DIFFERS 0, MISSING 0 (2 planned), UNSPECIFIED 0, CONTRADICTS 0.

## Ledger g6 (ah-top-2, 2026-12-10, agents @ 0abed1535a29)

### specs/CLI.md (index only)

- OK: all 37 linked spec files under specs/CLI/ exist; all `#anchor` links resolve except one.
- OK: commands in the table exist as clap subcommands (crates/ah-cli/src/lib.rs:466 `enum Commands`) for server, tui, task, session, snapshot, branch, manager, repo, config, webui, shell-completion, bundle, ask, research, spec, plan, implement, vm, cloud, executor, gc, search, lint, milestone, voice, workspace, execution-profile, direct launchers, code, review, login/logout, credentials, extensions, browser(-profiles), ssh/winrm, onboard, open, team/grants, profile, desktop, system.
- DIFFERS (trivial doc): anchor `CLI/task.md#ah-task---schedule` (specs/CLI.md:83) does not exist (heading is `### ah task create --schedule`). No issue drafted (one-character doc link; not worth an issue) — noted only.
- MISSING (deferred to specs/CLI/ audits, not drafted to avoid duplication): table rows `ah runtime` (CLI/runtime.md), `ah service` (CLI/webui.md), `ah chat` / `ah cloud-agent` (CLI/chat.md) have no top-level clap subcommand in crates/ah-cli/src/lib.rs:466. Claim check found nothing; owners are the specs/CLI/ sessions.
- UNSPECIFIED: many shipped top-level commands are absent from the index table (acp, threads, chat-history, history, mcp, exec, design, sandbox, health, accounts, account-limits, policy, agent-config, agent-hook, daemon, upgrade, audit, breakage-reports, vcs-activity, autocomplete, starting-points, servers, editor, editor-mux, telemetry, messages, inbox, notify, proposals, session-file, capabilities, approvals, scheduled-task, feedback, cursor-agent/cursor-gui/agy/minimax-code).

### specs/CLI-Repository-Selection.md

- OK: VCS root markers `.git`, `.hg`, `.bzr`, `.fslckout`, `_FOSSIL_`, walk-up from start path, canonicalisation (crates/ah-repo/src/repo.rs:801 find_repo_root, :852 determine_vcs_type).
- OK: CWD default when no --repo (crates/ah-cli/src/repo.rs:1266).
- OK (approx.): branch protection via VcsType::protected_branches (crates/ah-repo/src/vcs_types.rs:28) — per-VCS subsets rather than all four names for every VCS; minor, not drafted.
- OK (different wording): --workspace rejected locally by guard_cloud_and_browser_paths (crates/ah-cli/src/task.rs:2641).
- DIFFERS (high): `--repo` path is fuzzy-matched against catalog (`LIKE %spec%`) before the filesystem; by the code, `--repo .` can pick another repo (inferred, not run) → issues/2026-12-10-ah-task-repo-path-is-fuzzy-matched-against-the-repository-catalog-before-the-filesystem.org
- DIFFERS (low): detection error lacks VCS list/remediation hint; unknown URL error not actionable; --non-interactive does not exit 10 → issues/2026-12-10-repository-detection-failures-omit-the-checked-vcs-types-the-remediation-hint-and-exit-code-10.org
- Partial: URL lookup is substring LIKE on remote_url, not "canonical remote URL" (covered in the high issue).
- Could not check: remote-mode delegation (--remote-server) per command; tool-availability check before VCS commands.

### specs/CLI-FS-Snapshot-Provider-Selection.md

- OK: destination validation rejects /dev,/proc,/sys,/run and / (crates/ah-fs-snapshots/src/lib.rs:421 validate_destination_path).
- UNSPECIFIED: exemptions /dev/shm and `/run/user/<uid>/agentharborfs*` (lib.rs:449-458); validate_destination_path creates and then removes missing parent dirs as a probe (side effect).
- OK: highest score wins, 0 never selected, "No suitable provider found" (lib.rs:296 select_best_index, :313 provider_for); tie-break order ZFS, Btrfs, AgentHarborFS, Git (lib.rs:160 probe_providers).
- OK: explicit provider with score 0 fails with notes, never replaced (lib.rs:331 provider_for_kind).
- OK: probe_all_providers exists (lib.rs:268); macOS ZFS auto-policy (lib.rs:247).
- OK: macOS FSKit→interpose downgrade note names reason (agentharborfs.rs:1712; reasons in crates/agentharborfs/src/modes/fskit.rs:1274) and branch-create path consults it (agentharborfs.rs:1273-1286).
- OK: WorkingCopyMode isolated(auto)/cow-overlay/worktree/in-place (crates/ah-domain-types/src/fs_snapshots.rs:34).
- CONTRADICTS (low): score table Linux row (80 if mounted else 5; Git default) and macOS FSKit 80 vs code (80 when daemon reachable, else 0; macOS always 70) and FS-Snapshots-Overview:391 → issues/2026-12-10-the-provider-selection-score-table-contradicts-the-agentharborfs-probe-and-fs-snapshots-overview.org
- MISSING (planned: milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org WA3g / WA3m): § Inside a devcontainer full detection order (execution-environment key, REMOTE_CONTAINERS/CODESPACES) — only AH_EXECUTION_ENVIRONMENT=devcontainer is read (crates/ah-fs-snapshots/src/devcontainer_daemon.rs:38 marked_devcontainer, comment says "full detection order is WA3g's"); § Inside a VM guest (vm-guest marker) — no code reads it.
- Could not check: CLI JSON `error` field on provider failures across all commands.

### specs/Cargo-Target-Lifetime.md

- OK: target root path and workspace id = first 16 hex of sha256 of checkout path (nix/devshell.nix:885-886); `.ah-checkout` written (devshell.nix:897).
- OK: every test named in the spec's "Observed by" lines exists in tests/{sweep-cargo-target-lru,prune-cargo-target-root,prune-cargo-target-units,cargo-target-run-bound}-test (scripted grep, no misses).
- OK: CTL-AREQ1 defaults cap 40 %, idle 6 h / 1 h below floor (scripts/sweep-cargo-target-lru.sh:145-151); floor = max(5 % capped at 100, guard+10), guard 42 macOS / 15 Linux / AH_HOOK_MIN_FREE_DISK_GB (scripts/lib/cargo-target-root.sh:215); AH_CARGO_TARGET_FREE_FLOOR_GB (sweep:286).
- OK: CTL-AREQ6/7 entry point defaults --max-idle-days=3, --max-unused-days=3 (scripts/prune-cargo-target-root.sh:71-72); dev shell launches LRU sweep with --max-idle-days=3 (devshell.nix:924). Note: the individual scripts default both to off when called directly; spec wording "defaults to 3" read as the entry point's default (not drafted).
- OK: CTL-AREQ9 package cargo-target-prune → ah-cargo-target-prune (nix/packages.nix:715-737), just recipe prune-cargo-target-root (Justfile:10562).
- OK: CTL-AREQ10 --active-checkout-hours 72 (sweep:147). CTL-AREQ11 --max-run-seconds 7200/3600 (sweep:151, units:170).
- Not re-verified line by line (backed by named passing tests per milestones/Cargo-Target-Lifetime.milestones.org): lsof backend details, exit codes 75/78/124, here-string ban.

### specs/Cargo-Workspace-Guidelines.md

- OK: root [workspace.package] holds version/edition/license/authors/repository (Cargo.toml); cargo-sort --grouped pre-commit hook (.pre-commit-config.yaml:82); 289/315 members inherit package fields.
- DIFFERS (low): 26 members keep own version/edition/etc.; ~1041 local version pins; 337 local `features` keys; 75 without description; no lint → issues/2026-12-10-crate-manifests-do-not-follow-the-cargo-workspace-guidelines-and-nothing-checks-them.org
- Could not check: § 5 three-group ordering of [workspace.dependencies] (not parsed by grouping).

### specs/Cursor-Launcher.md (status RESEARCH; milestones/Cursor-Launcher.milestones.org)

- OK: deeplink builder (URL prefix, workspace= basename, 10 kB cap, .env and exfil pre-check) crates/ah-agents/src/cursor_deeplink.rs:29,201-214; typing fallback on pre-check reject; `cursor -n <exec_path>` new window (cursor.rs:1787); window wait + focus re-verify before submit (cursor.rs:1609,1641); headless --trust, stream-json (cursor.rs:777,903); sandbox.mode disabled in cli-config (cursor.rs:397, OQ10); pinned GUI version 3.11.19 (cursor.rs:1506).
- DIFFERS (low): spec still RESEARCH and names `ah cursor` as GUI path; `ah cursor` = CursorCli, GUI = `ah cursor-gui`; submit uses Return keystroke, not AXPress per OQ6 → issues/2026-12-10-cursor-launcher-spec-names-ah-cursor-as-the-gui-launcher-but-it-runs-the-cursor-cli.org
- MISSING (planned: Cursor-Launcher.milestones.org CU2): composer read-back before submit (step 5).
- MISSING (planned: CU3): chatId persistence and `--resume` follow-ups.
- MISSING (planned: CU1): --user-data-dir isolated instance mode.
- Already recorded: skills written to .cursor/rules/<name>.md (claim by 3p-a, specs/3rd-Party-Agents/Cursor.md:80).

### specs/Composable-Branch-Agent-Workflow.md

- OK: `ah branch` bare = interactive pick+enter; create/enter/exec/list/delete subcommands (crates/ah-cli/src/rest_branch_cmd.rs:54-88); exec requires `--` and runs without shell.
- OK: branch env AH_BRANCH_ID/AH_BRANCH_PATH/AH_SNAPSHOT_PROVIDER + compat AH_BRANCH_EXEC_PATH/AH_BRANCH_PROVIDER/AH_BRANCH_TASK_ID, AH_SNAPSHOT_CLEANUP_TOKEN cleared (crates/ah-cli/src/branch_context.rs:116-133); exit 127/126 on spawn failure (branch_context.rs:319-326).
- OK: launcher flags --no-record, --no-viewer, --no-sandbox, --fs-snapshots (common_agent_flags.rs:688,706,551; sandbox_selection.rs:132); viewer suppressed without terminal (common_agent_flags.rs:864).
- OK: /run/ah/sandbox-context (crates/ah-snapshot-service/src/lib.rs:39).
- CONTRADICTS (low): `ah branch create --no-enter` / "default: latest" and `ah <agent> --no-snapshots` documented, not accepted; CLI/snapshot.md says create never enters → issues/2026-12-10-composable-branch-workflow-documents-no-enter-and-no-snapshots-flags-that-do-not-exist.org
- DIFFERS (medium): provider discovery chain — no /.agentharborfs/context, no .ah/branch-context, env AH_SNAPSHOT_PROVIDER used, sandbox context overrides --fs-snapshots → issues/2026-12-10-ah-agent-fs-snapshot-does-not-discover-its-provider-from-the-specified-context-files.org
- MISSING (not drafted: the section is a design proposal "Current (awkward)" vs "New (composable)", with no requirement wording or milestone): REST task executor still provisions via provision_workspace (crates/ah-rest-server/src/executor.rs:9024) rather than `ah branch create` + `ah branch exec`.
- Could not check: `ah plan` iterative defaults (--iterations) — belongs to Iterative-Planning.md audit.

### specs/Clickable-Identifiers.md

Context: milestones/2026-11-16-Clickable-Identifiers.milestones.org — only CLK1 (design check, registry prototype, benchmarks, spec lint) is completed; CLK2–CLK13 are `planned` (CLK3 shows partial work on agents: crates/ah-tui-multiplexer/src/view_placement.rs, crates/ah-cli/tests/split_routine_zellij.rs, Multiplexer::tag_pane/find_tagged_panes in crates/ah-mux-core/src/lib.rs:329,349).

OK

- crates/ah-identifiers exists (registry.rs, hex_prefix.rs, exact.rs, token.rs, annotate.rs, kind.rs), aHash keyed hash (Cargo.toml), `annotate_line` (annotate.rs) as the one routine.
- Kind precedence in `Registry::resolve` (crates/ah-identifiers/src/registry.rs:351): URL, session name/handle, file, requirement, milestone, issue, commit (≥7 hex, MIN_COMMIT_DIGITS), session id prefix (≥8, MIN_SESSION_DIGITS) — matches § Kind precedence for the kinds present.
- Benchmarks registry_lookup.rs / annotate_screen.rs exist and run as tests (test = true); crates/ah-recorder/benches/annotation_cost.rs exists; `[profile.dev.package.ah-identifiers] opt-level = 3` in Cargo.toml:1285 as § Measurements states.
- crates/ah-cli/tests/spec_areq_coverage.rs exists and targets this spec.
- Existing file-link contract: LinkSpans timestamp as decimal string, legacy number accepted (crates/ah-rest-api-contract/src/link_map.rs:24-45, test at :436-449); ResolvePathRequest {token,line,col,at_snapshot,cwd} → {candidates,resolution} (link_map.rs:284,304) match § Transport.
- `keys:activate-current-item` / `keys:dismiss-overlay` exist (crates/ah-tui/src/settings.rs:408,451).
- Listed existing implementation files (link_resolver.rs, passthrough_recorder.rs, format.rs, link_map.rs, hit-test.ts, click_to_open.rs, switchable.rs, compositor.rs, editor_mux.rs, terminal-links.ts, terminal-buffer-text.ts, terminal-smart-links.ts, LinkifiedText.tsx, file-link-opener.ts, hit_test.rs, link_spans_persist.rs, e2e_click_to_open.rs) all exist.

MISSING (planned — no issue drafted)

- Registry sources, miss table (16 MiB bound), annotation stage in the recorder, IdentifierSpans session event, retractions, broker per-viewer filtering of session targets — planned: CLK2/CLK4/CLK6. ah-identifiers is used only by benches (no production dependents; crates/ah-recorder only for its bench).
- Component-suffix file table replacing the basename index; ranking tie-break "most recently modified" (current link_resolver.rs:395 ranks cwd, modified, length, then lexicographic) — planned: CLK2.
- Milestone/issue/requirement kinds end to end — planned: CLK5. Commits and session ids — CLK6. URLs and retiring WebUI matchers — CLK7.
- marking-styles.json shared style table — planned: CLK8. Per-kind open commands, `open.<kind>.*`, `session-viewer.*` keys, WebUI sidebar per kind — CLK9.
- Shared split routine and consumer migration — planned: CLK3 (partially landed; not verified).
- specs/Glossary.org, ah-lib/specs/Glossary-Files.md, glossary kind and tooltips, `session-viewer.tooltip-delay-ms` — planned: CLK12/CLK13 (glossary today is specs/Glossary.md).
- Absent tests named in "Key implementation files": crates/ah-tui/tests/e2e_marks_follow_screen.rs, crates/ah-recorder/tests/annotation_stage.rs, crates/ah-cli/tests/split_routine_tmux.rs, crates/ah-identifiers/tests/, tests/e2e-tests/acp-client-runs-scenario/tests/clickable_identifiers_matrix.rs — planned: CLK2–CLK4, CLK10.

CONTRADICTS

- Wire table (`id_kind`, target fields, :458-459) omits the glossary kind and {term, definition, anchor} target required at :444, :582, :792 and by CLK-AREQ2/10; IdentifierSpans layout freezes once shipped → issues/2026-12-10-clickable-identifiers-wire-table-omits-the-glossary-kind-and-target.org (low).

UNSPECIFIED (no issue)

- § Opening gives placeholders for file, commit, session, URL only; none for milestone/issue/requirement/glossary, although `open.<kind>.command` covers them.
- `session-viewer.side-split-direction` default: table says `default-split-mode`, § Split routine says "`auto` by default"; consistent only while default-split-mode is `auto`, and default-split-mode also allows `none`, which side-split-direction does not accept (Configuration.md:1650, :5856).
- § Measurements "207 marks of all seven kinds" predates the glossary kind (8 kinds after CLK-AREQ10); harmless.

Could not check

- Measured timings (no runs allowed); CLK3 partial split-routine code vs § Split routine layout rules; WebUI rendering behaviour (TLINK re-basing) — planned CLK7/CLK8.

### specs/Command-Execution-Tracing.md

- OK CET-AREQ1 (SIP drop-in replacements): live_anti_halting_record test present (crates/ah-cli/tests/live_anti_halting_record.rs); § 7 symbols (exec_image_compat/injection_verdict) referenced by tests; not re-derived on macOS.
- MISSING (planned: self-declared `[status:proposed]` gap, spec lines 41-70, "the producer that fills them is not built yet") CET-AREQ2..7 pipeline byte counts: no CommandStdio/PipeIo in crates/ah-command-trace-proto/src/messages.rs; PipelineStage (crates/ah-rest-api-contract/src/types.rs:4997) lacks input_bytes/signal; tool_result_with_metrics used only in types.rs and an ah-tui test; acp_bridge/fixture converter carry no pipeline_stages; none of the 9 named tests exist. No issue drafted.
- OK Passthrough Recorder Mode: `ah agent record --passthrough --cmd --session-socket --parent-recorder-socket` (crates/ah-tui/src/record.rs:4905-4929); default grace 5000 ms (crates/ah-recorder/src/passthrough_recorder.rs:491); `ah show-sandbox-execution CMD --id --session --session-socket` (crates/ah-cli/src/show_execution.rs:53-74); Windows piped backend test passthrough_recorder_windows_piped present.
- DIFFERS (low) Runtime Modes: marker removed lazily at first exec, kept in allowlist / remote-routing mode → issues/2026-12-10-cet-runtime-modes-misstates-when-the-passthrough-marker-is-removed.org
- OK Runtime Modes other bullets: AH_CMDTRACE_SKIP_REWRITE guard, AH_CMDTRACE_HIDE_PRELOAD_ENV, AH_CMDTRACE_DISABLE_AUTO_PROPAGATION + honour_leave_marker and its 4 named tests present.
- OK Several copies of the shim: shim_artifact::loaded_in_process, launcher_reuses_loaded_shim.rs, `__stk_copy_role`, stacked_shim_copies_macos.rs, copy_election tests present.
- MISSING (medium) Build-tool monitors beside the shim [status:approved]: whole REPRO_MONITOR_BLESSED_DAEMON mechanism + ~25 named tests absent on agents (work on branch rq-ahsbx/monitor-blessed-daemon-v2 per issues/2026-11-08-the-command-trace-shim-follows-a-process-started-without-the-session-environment.org, "pending landing", but not tracked as a gap) → issues/2026-12-10-the-approved-build-tool-monitor-blessing-is-not-on-agents.org
- OK § 1 fork-window rules: FORK_LOCK_PATIENCE 100 ms / first pause 10 µs (crates/ah-command-trace-shim/src/posix.rs:873,879); fork_exec_window.rs, fork_exec_environment.rs present.
- CONTRADICTS (low) § 1 "recorder deduplicates CommandStart" vs Future Work "treats every CommandStart as authoritative"; no dedup found → issues/2026-12-10-cet-claims-the-recorder-deduplicates-commandstart-and-its-future-work-says-it-does-not.org
- OK § 2: DEFAULT_SEND_BUFFER_BYTES = 1 MiB (crates/ah-command-trace-client/src/lib.rs:51); F_DUPFD_CLOEXEC move to >=1000 (lib.rs:323); recorder_fd_ownership.rs present.
- OK § 3-6, 8-10 by presence of named tests/files (signal_context_wait.rs, signal_write_interposers_macos.rs, dlopen_constructor_thread.rs, seccomp_sandboxed_image.rs, child_preload_preservation.rs, shim_process_identity.rs, shim_output_capture.rs, shim_injection_smoke.rs). § 5 fcntl hook is Linux-only (posix.rs:1734), consistent with "macOS avoids variadic fcntl".
- OK Operational: AH_CMDTRACE_LOG read in crates/ah-command-trace-shim/src/lib.rs; milestones/R9.status.md and specs/SC8-In-VM-Recording.md exist.
- Trivial: spec line 987 links the closed issue about the .NET SDK hanging at start-up under the command-trace shim. That record was removed from `issues/` when it was closed (commit a8f2be11654), so the link is dead. Not drafted.
- UNSPECIFIED: shim passthrough test-only disable hatch (ENV_DISABLE_SHIM in passthrough.rs from_env_impl) and stale-skip-guard clearing in allowlist mode only described in Proxy-Driven-Command-Routing.
- Could not check: macOS-only behaviour (§ 7 arm64e probing, drop-in replacement mapping) beyond test presence; signal-safety internals of § 9; seccomp § 10 semantics; whether listed launchers all call loaded_in_process.

Counts: OK ~12 groups, DIFFERS 1, MISSING 1 (+6 planned CET-AREQ2..7), UNSPECIFIED 1, CONTRADICTS 1.
