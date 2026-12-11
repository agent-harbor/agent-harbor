# Threat-model audit: tm-ah-relay (hub relays, end to end), 2026-12-10

<!-- cspell:ignore neutralised objectkind -->

Session `tm-ah-relay`, run at cloud-mgr's direction through audit-mgr. The
audit followed every message the hub relays or stores, from one client
through the hub to the other, against the hub's trust model: the hub is
assumed malicious or compromised for the confidentiality and integrity of what
it carries.

Audited at `agents` = `daf6460d2bc713237f805e613e51de33d536c9fc` (cited
`@daf6460d2b`). The brief named `455b516656`, an ancestor of that tip. Before
filing, the mirror was refreshed to `c6725f1631`. None of the cited files had
changed, and no issue added since covers these findings.

Method: light mode. Code reading only, with `rg` over the sparse checkout and
`git show` / `git grep` at the tip. Nothing was built, run or tested.

- Two reviewers read the enrollment, executor, email and lifecycle relays
  and the history, feedback and account-limits relays. I read the vault
  relay myself.
- Two further reviewers re-read every filed candidate adversarially before
  it was filed, and confirmed each one. Their corrections are in the issues.
- Each finding was de-duplicated against `issues/` and audit-mgr's claim
  ledger (`audit-claim check`), then claimed (`audit-claim add` / `update`).
- No spec or code was edited.

## Surfaces read

- **Hub, vault relay:** `crates/ah-rest-server/src/handlers/vault_enrollments.rs`,
  `handlers/vault_objects.rs`, and the route mount (`server.rs:3994-4031`,
  open server only).
- **Hub, enrollment and executors:** `handlers/executor_enrollment.rs`, all of
  `enrollment/`, `fleet_lifecycle_relay.rs`, `handlers/fleet_sessions.rs`,
  `handlers/email_relay.rs`, `email_inbound.rs`, and the relay verifiers in
  `ah-bot-manager`.
- **Hub, history and limits:** `history_sync.rs` (the daemon's runner for the
  history adapters, not a hub relay), `feedback_relay.rs`, `account_limits/relay.rs`,
  `account_limits/sync.rs`, `account_limits/sync_windows.rs`,
  `handlers/chat_history_import.rs`, `session_index.rs`.
- **Hub, auth middleware:** `middleware/tenant.rs`, `auth/named_api_keys.rs`,
  `handlers/api_key_session.rs`, `data_auth.rs`, `recording_upload_auth.rs`.
- **Clients, vault:**
  - `crates/ah-vault` (`object.rs`, `vault.rs`: device join, roster,
    handover, sealing, `write_sealed_object`; `provenance.rs`, `team.rs`);
  - `crates/ah-vault-crypto` (`envelope.rs`, `aead.rs`);
  - `crates/ah-vault-sync-client` (`client.rs`, `objectkind.rs`, the
    shared-object test);
  - `crates/ah-cli/src/credentials/` (`sync.rs`, `custodian_sync.rs`,
    `device_enrollment.rs`, `vault_bridge.rs`).
- **Clients, fleet and daemon:** `crates/ah-cli/src/fleet/{mod,declared,vault_join}.rs`,
  `server/enrollment_pool.rs`, `server/session_identity.rs`,
  `server/in_vm_local_services.rs`, `daemon/vault_sync_startup.rs`,
  `daemon/account_limits_sync.rs`.
- **Clients, search and history:** `session_search_cmd.rs`, `search.rs`,
  `rest_cli.rs`, `history_cmd/`, `chat_history_cmd.rs`,
  `chat_history_bundle_cmd.rs`, `chat_history_staleness.rs`,
  `session_resume_archived.rs`.
- **Read at the tip without checkout:** `crates/ah-local-db` (`tenant.rs`,
  `enrollment.rs`, placement, `executor_team_authorizations.rs`,
  `executor_policy.rs`, `chat_history/session_index.rs`, `bundle.rs`);
  `crates/ah-rest-client/src/client.rs`; `nix/ah-linux-nixos-base.nix`.

## Model and spec sections checked

- `specs/Hub-Trust.md`: all of it. Nothing there is implemented (Proposed), so
  the missing endorsement machinery is not itself a finding. Its premise
  (signed bindings checked by clients, never taken from the hub) was the test
  applied throughout.
- `specs/Credential-Threat-Model.md`: assets, T5, T6, and controls 8, 10, 12,
  13, 14 and 16.
- `docs/Security-Review-Threat-Model.md`: actors, Vault and Team State, and
  Vault-Sync HTTP and Object IDs.
- `specs/Platform-Login-and-Credential-Sync.md`: Device Enrollment and Trust,
  revocation, Hosted vault storage, Team Sharing, Sync Protocol.
- `specs/Credential-Minting-and-Sync.md`: Open-Server Blind Relay.
- `specs/Self-Hosted-Fleet.md`: §3.2.1, §3.2.2, §3.5, §3.6.1, §3.6.2.
- `specs/Executor-Enrollment.md`: §2.3.3 and §2.4.1-§2.4.5.
- `specs/Hub-Synced-Session-Search.md` and `specs/Chat-History-Sync-State.md`:
  the import route, sealing, uploader and plaintext rules.
- `specs/Remote-LLM-Proxy-Held-Login-Custody.md`: handover objects only.

## Findings filed (all confirmed by a second reader; reported to audit-mgr)

1. a security record held until its fix lands.
2. a security record held until its fix lands.
3. **Medium.** A server-side revoke of a self-enrolled or declared executor
   is undone by its daemon's re-mint, under the same id and with its team
   shares.
   Issue: `issues/2026-12-10-a-server-side-revoke-of-a-self-enrolled-executor-is-undone-by-its-daemons-re-mint-security.org`.
   - Actor: a revoked device.
   - Live, and observed on the fleet (2026-11-18 record).
4. **Medium (low end).** Session search, excerpt and history output prints
   indexed agent text with terminal escape sequences intact.
   Issue: `issues/2026-12-10-session-search-excerpt-and-history-output-prints-indexed-agent-text-with-terminal-escape-sequences-intact-security.org`.
   - Actors: an agent, another org member (through the hub's index), or a
     hostile hub.
   - This is a missing control.
   - Live.

## Already claimed elsewhere (not filed here; evidence noted)

- **Vault relay request scoping**: HELD, fix pending. <!-- 4b: neutralised -->
- **tm-ah-cred:** a security record held until its fix lands.
- **tm-ah-cred:** a security record held until its fix lands.
- **tm-ah-hub:** a security record held until its fix lands.
- **tm-ah-webui:** a security record held until its fix lands.

## Deferred (ranked; not filed)

1. **Vault service-object id binding**: HELD, fix pending. <!-- 4b: neutralised -->
2. **The hand-off monitor's calls to the hand-off target have no timeout and
   no size limit.**
   - Feedback relay first (`executor.rs:4454-4465`, `:8432-8440`); the
     `RestClient` has no timeout (`ah-rest-client/src/client.rs:246-250`,
     `:489-494`); bodies are read whole (`:4157`, `:2003`).
   - A stalling VM-side server blocks cleanup, so the VM outlives its task.
   - The actor (an agent controlling the in-VM server) was not verified.
     Medium if it can.
3. **Daemon merged fleet-session view**: HELD, fix pending. <!-- 4b: neutralised -->
4. **Email Channel inbound relay**: HELD, fix pending. <!-- 4b: neutralised -->
5. **`GET /api/v1/chat/email/quarantine` takes `org_id` from the query string**
   (`email_relay.rs:243-248`), with no `TenantContext`. It is a cross-tenant
   IDOR, latent because production never writes that store. Low.
6. **The account-limits sync worker reads the hub's answer unbounded**
   (`daemon/account_limits_sync.rs:475-479`, `:521-547`; the spec says 8 MiB)
   and stores every pulled row (`account_limits/sync.rs:938-956`).
   Availability only, opt-in. Low.
7. **The chat-history import route records no uploader**
   (`chat_history_import.rs:446-459`, contrary to
   `Hub-Synced-Session-Search.md:1124-1128`). Its 200 body and refusal logs
   name every chat's ids in the clear (`bundle.rs:924-956`, contrary to
   `:865-866`; the spec contradicts itself). No shipped client uses the route.
   Low.
8. **The chat-history backfill staleness probe opens any object the relay
   returns for a profile** (`chat_history_staleness.rs:461-472`, `:504-511`),
   with no id, kind or version check. It can only steer advice. Low.
9. **`ah session resume` of an archived session trusts the hub's unsigned
   `events.ahr` transcript and cwd** (`session_resume_archived.rs:360-395`,
   `:985`). It forges conversation history for a local `--resume`. Low, a
   design gap.
10. **Design notes, not ranked:**
    - Revoking a vault device does not revoke its hub REST credential, so
      hub-synced chats stay readable (latent until a client syncs chats).
    - The import route unlocks the whole vault on the hub to use only the
      identity key (`chat_history_import.rs:207-221`); the operator approved
      this under HSS-AREQ10.
    - `ah credentials sync`'s `sync_pass` PUTs every ledger id on every pass,
      without the OBS-M16 `changed_since_sync` filter that
      `VaultSyncClient::push` has (`sync.rs:706-731` vs `client.rs:247-262`).
      That is a load regression.

## Checked and sound (no finding)

- **Vault enrollment relay, path safety:** ids are alphanumeric, documents are
  bounded, entries expire and are capped, and writes are atomic.
- **Vault object relay concurrency:** the version check and the write are
  one locked step; temporary files are `O_EXCL` with mode 0600.
- **Account objects at materialization:** `acct_` envelopes are re-checked
  against their id (`vault_bridge.rs:909-917`).
- **Shared objects:** M7 refresher provenance is enforced on pull and on
  conflict.
- **Handover objects:** the outer layer is sealed to the target device's key,
  the inner layer is under the UMK, and the inner id is checked
  (`vault.rs:1346-1410`).
- **Join pins:** a declared, held or roster pin refuses a foreign vault's
  grant before anything is written (`device_enrollment.rs:660-707`).
- **Enrollment tokens and SVIDs:**
  - bootstrap `jti` single use is atomic, and pickup redemption is
    transactional and constant-time;
  - SVID renewal binds serial, org and time;
  - hosted gateway tenant binding holds;
  - SDK tokens are allowlisted, and recording-token scopes are enforced.
- **Chat-history bundle:** entries are bound to the header digest and their
  index, and the recipient key comes from the device's own `umk.json`.
- **Feedback relay:** it reads no local `content_dir`, serves relayed content
  under the server's CSP, and forwards an answer before recording it.
- **Account-limits relay:** path encoding, its own credential, the 8 MiB
  reader bound, and the device id taken from the credential binding.

## What I couldn't check

- The `platform` submodule: hosted `ah-vault-sync` RLS policies, which roles
  hold which verbs, and the hosted enrollment relay. None of it is in this
  checkout.
- Anything at runtime: no terminal behaviour was observed, and no relay was
  exercised.
- Whether hosted production enables BYO and self-enroll.
- Whether an agent inside a hand-off VM can control the VM-side server.
- The PostgreSQL snippet path (`pg_session_index.rs`).
- The client of the chat-history sync to the hub, which is not built
  (`issues/2026-12-08-ah-chat-history-sync-is-documented-but-not-built-so-cli-doc-flag-parity-fails.org`).
- `Remote-LLM-Proxy-Held-Login-Custody.md` beyond handover sealing; the LLM
  proxy itself is tm-ah-proxy's area.
