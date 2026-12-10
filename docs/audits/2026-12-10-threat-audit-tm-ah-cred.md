# Threat-model audit tm-ah-cred: credential minting and sync (2026-12-10)

<!-- cspell:ignore neutralised -->

Audit session `tm-ah-cred@audit-mgr`.

## Scope and method

- **Revision audited:** `origin/agents` @ `455b516656b4f663592118fd1dc61173c1ecb84c`. The brief
  named f358c1fb7f, but the tip had moved by the time of the clone. Every citation is
  `path:line@455b516656`. Before the last commit, every cited code path was re-checked against
  `origin/agents` @ `daf6460d2bc7`: nothing had changed, and no duplicate issue had landed.
- **Method:** light mode. Code was read with `rg`, `git show` and `git grep` only: no builds, no
  tests, no tools run, no network.
  - Two sub-agents audited: one the sync/vault/relay path, one the credential broker and
    image guard. The session read the minting and local-storage path itself.
  - Every candidate was re-read by a second, independent sub-agent, which had to agree on
    the defect, the reachability from a listed actor, and the severity. Only agreed findings
    were filed; the rest are deferred below.
- **De-duplication:** `issues/` at the tip, plus the shared claim ledger (`audit-claim check`)
  before drafting. Everything already routed (see the brief's list) and every claim by other
  sessions was skipped.

## Surfaces read

| Surface                  | Paths (all @455b516656)                                                                                                                                                                                                                                                                                                                                                                                                           |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Minting                  | `crates/ah-cli/src/credentials/mint.rs`, `crates/ah-cli/src/executor/mint_token.rs`, `crates/ah-credentials/src/cdp_mint.rs`, `crates/ah-cli/src/credentials/service_oauth.rs` (PKCE loopback), `contrib/terraform/aws-session-provisioning/scripts/mint-credential.sh`, `crates/ah-cli/src/credentials/aws_provisioner_cmd.rs` (env input)                                                                                       |
| Local storage            | `crates/ah-credentials/src/storage.rs` (modes, symlinks, atomic writes, path construction), `crates/ah-cli/src/credentials/import_browser.rs`, `crates/ah-cli/src/credentials/setup_browser.rs`, `browser-credentials-migration` cookie store hardening                                                                                                                                                                           |
| Email magic-link channel | `crates/ah-credentials/src/email_link.rs`, `crates/ah-rest-server/src/handlers/login_mailboxes.rs`                                                                                                                                                                                                                                                                                                                                |
| Sync / vault             | `crates/ah-cli/src/credentials/{sync,sync_policy,custodian_sync,vault_bridge,custody,device_enrollment,vault_accounts,hub_view,adoption,projection,share}.rs`, `crates/ah-vault` (`vault.rs`, `object.rs`, `device.rs`, `umk.rs`), `crates/ah-vault-crypto` (`envelope`, `aead`, `wrap`), `crates/ah-vault-sync-client`                                                                                                           |
| Server side of sync      | `crates/ah-rest-server/src/handlers/{vault_objects,vault_enrollments,credentials,llm_proxy,account_switch,account_picker,connector_credentials}.rs`, `middleware/tenant.rs`, `data_auth.rs` (session listener gate, data endpoints), `sdk_auth.rs` (SDK token allowlist)                                                                                                                                                          |
| Broker / guard           | `crates/ah-credential-broker/src/*`, `crates/ah-image-credential-guard/src/lib.rs`, `crates/llm-api-proxy/src/{connector_broker,credential_broker,mitm,main}.rs` (relevant parts), ah-cli connector launch (`extensions_launch.rs`, `connector_broker_launch.rs`, `service_credentials.rs`), ah-agents launchers (amp, claude, cursor, qwen, `mcp_config`, `extensions_translate`), `ah-extensions` schema/floor/`gateway_launch` |

## Model sections checked

- `specs/Credential-Threat-Model.md`: assets, T4 to T7, and controls 1, 3, 5, 7, 8, 12, 13, 14
  (spot), 15 and 16.
- `docs/Security-Review-Threat-Model.md`: Login/OAuth, Local Credential Storage, Vault and Team
  State, Vault-Sync HTTP and Object IDs.
- `specs/Credential-Minting-and-Sync.md`: Minting Flow, seal convergence, Registry ⇄ Vault
  Bridge, deletion tombstones, Sync Policy by Tier, held logins and handover, Open-Server Blind
  Relay.
- `specs/Platform-Login-and-Credential-Sync.md` § Device Enrollment and Trust (revocation).
- `specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held logins.
- `specs/Self-Hosted-Fleet.md` §3.6.1.
- `specs/Department-SaaS-Connectors.md`: Vault Sealing, rule 3, Listener access (M7d).
- `specs/Restricted-Sessions-and-Credential-Isolation.md`: Use vs. Extract.
- `specs/Cloud-VM-Base-Images.md`: image credential guard table.

## Findings filed (5, all security; confirmed by a second reader)

One high and four medium.

| #   | Issue                                      |
| --- | ------------------------------------------ |
| 1   | a security record held until its fix lands |
| 2   | a security record held until its fix lands |
| 3   | a security record held until its fix lands |
| 4   | a security record held until its fix lands |
| 5   | a security record held until its fix lands |

Each was sent to audit-mgr as a SECURITY message as soon as it was confirmed.

## Deferred (ranked; not filed)

1. **Vault relay request scoping**: HELD, fix pending. <!-- 4b: neutralised -->
2. **Held-login handover on sync**: HELD, fix pending. <!-- 4b: neutralised -->
3. **Vault object envelope binding**: HELD, fix pending. <!-- 4b: neutralised -->
4. **Static credential egress hosts**: HELD, fix pending. <!-- 4b: neutralised -->
5. **M20 `llm-api-proxy credential-broker-serve` accepts any local client**
   (`crates/llm-api-proxy/src/credential_broker.rs:835-938`, loopback TCP, no token or peer
   check). Use only (no extraction). Not started by `ah` (`specs/LLM-Request-Capture.md:531-532`).
   Low now, medium when deployed on a multi-user host.
6. **M20 broker follows redirects with the key attached** (`credential_broker.rs:690-705`;
   reqwest's default policy strips `Authorization` but not `x-api-key`). Latent.
7. **Image credential guard gaps** (`crates/ah-image-credential-guard/src/lib.rs`):
   - an empty `/etc/shadow` field counts as locked (`:422-427`);
   - identity material is searched under `var/lib/agent-harbor/...` while the image daemon uses
     `/var/lib/ah/enrollment-daemon` (`:59-62`, `:514-531`), and `key.pem`/`cert.pem` are missed;
   - `authorized_keys2` is not checked;
   - `scripts/dev-vm/build-tart-image.sh` skips the scan.

   Latent (the external image pipeline was not checked).

8. **Agent MCP configuration files**: HELD, fix pending. <!-- 4b: neutralised -->
9. **Qwen agent launch**: HELD, fix pending. <!-- 4b: neutralised -->
10. **Vault sync pull integrity**: HELD, fix pending. <!-- 4b: neutralised -->
11. **Pull installs objects without opening them** (`crates/ah-vault/src/vault.rs:1795-1804`),
    including the local-only `session_`/`payment_` namespaces. DoS only.
12. **Debug derives on plaintext-bearing types** (`RegistryVaultPayload`, `FactorVaultPayload`,
    `BrowserProfileVaultPayload`, `CredentialEntry`, `CapturedCredential`, `LoginInput`). No
    production log sink was found.
13. **Enrollment approval fingerprint minimum is 64 bits**
    (`crates/ah-cli/src/credentials/device_enrollment.rs:56`).
14. **Team Key rotation on member removal has no production caller** (`Vault::remove_team_member`).
    Latent: vault teams cannot be created in production yet.

## Checked and sound (no finding)

- **Mint:** `claude setup-token` output is teed with the token redacted; `--from-stdin` uses the
  no-echo secret prompt; Codex/Gemini mint in an isolated temporary HOME.
- **CDP mint:** uses `--remote-debugging-pipe` on Unix (no TCP DevTools port); the TCP fallback
  binds port 0 on loopback without `--remote-debugging-address`.
- **Credential storage:** `0700` directories and `0600` files, symlinks and non-regular files
  refused, writes are atomic with `O_NOFOLLOW`, account and agent names validated before path
  construction.
- **Managed browser profile cookie DB:** permissions hardened (`harden_cookie_storage_permissions`).
- **`mint-credential.sh`:** the secret stays in shell memory; `set +x`, `umask 077`, CLI history
  refused; the key is deleted if the vault refuses it.
- **Control 16:** no `AWS_SECRET_ACCESS_KEY` handed to a child; `AH_AWS_SECRET_ACCESS_KEY` is input
  only and scrubbed by `server_secrets`.
- **Session listener:** a session capability token reaches only data/session routes; credential
  mutations are not data endpoints. The SDK token allowlist does not include `/credentials` or
  `/vault`.
- **Magic-link channel:** DKIM/SPF domain allowlist, initiation correlation, single use; login
  mailboxes are owner-scoped by `(org_id, user_id)`.
- **PKCE loopback login (`service_oauth.rs`):** state is checked, and the verifier is bound.
- **Vault sync:** object-id validation on client and server; bearer tokens redacted in errors; the
  approver re-verifies the enrollment request and recomputes the fingerprint; `seal_payload`
  refuses to seal rotating logins under the UMK; projection and handover envelopes keep a
  UMK-sealed inner layer.
- **Connector broker:** first-party connector tool arguments cannot inject a placeholder
  (`is_object_id` forbids `:`); the connector broker sets `redirect::Policy::none()` and
  `https_only(true)`.

## Could not check

- The hosted platform relay and `platform/` (not in the checkout). This includes whether
  `platform/` starts `credential-broker-serve`.
- **Vendor-side connector behaviour**: HELD, fix pending. <!-- 4b: neutralised -->
- Host hardening settings on fleet hosts, and macOS defaults. <!-- 4b: neutralised -->
- The external `ah-vm-image-templates` pipeline that runs the image guard.
- Server request-body logging middleware, and how a MultiTenant non-hosted server issues JWTs.
- Controls 2, 4, 6, 9, 10, 11 of `specs/Credential-Threat-Model.md` (signing, hardware custody,
  TLS listener, the hard-credential gate, executor REST credential, display-is-disclosure).
- The `*_login.rs` provider flows beyond `service_oauth.rs` and `email_link.rs`, and
  `claude_full_login.rs` custody.
