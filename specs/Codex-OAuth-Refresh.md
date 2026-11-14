# Codex OAuth Refresh, Entitlement Sync and Unattended Re-Login Interface

**Status:** Approved by the operator on 2026-10-26 with the recommendations for O1–O7
(§ Open Questions). Lives on the `codex-refresh` feature branch; not yet landed on `agents`.
Milestone progress is tracked in § Proposed Milestones. M1 is implemented in
`crates/ah-credentials/src/codex_account.rs`; M2 is described in § M2 as built.

## Summary

Stored Codex (ChatGPT-login) accounts hold an OAuth token set. The access token expires
within hours; the refresh token rotates on every use. This document specifies:

1. A **native OAuth refresh** for a stored Codex account using the `refresh_token` grant, with
   the rotated refresh token and the id_token claims written back to the sealed custody record.
2. **Proactive scheduling** of that refresh through the existing per-executor refresh
   orchestrator, so tokens are refreshed before expiry.
3. A **device-code re-login fallback**, used only when the refresh token is rejected. The
   operator reads a code and approves it in a browser. Nothing is typed by AH.
4. **Sealing** of operator-provided second-factor material (TOTP seed; passkey import deferred)
   into the vault as sealed objects. AH does not enrol factors at OpenAI. (`SecretTier::TwoFactor` labels the audit events for factor use; it does not add storage protection. See § Tier label.)
5. A **custody contract and out-of-process plug-in interface** for an unattended re-login
   driver. The driver is out of band (operator or a non-Claude tool). This document specifies
   the interface only.
6. An **entitlement link**: the id_token `chatgpt_plan_type` on every successful refresh updates
   the stored plan, so account selection sees downgrades and upgrades.

Deliverable 6 (the user-machine runbook) is written in the build phase, after approval.

## Scope and AUP Boundary

### In scope (BUILD)

- OAuth refresh grant, custody write-back, idempotency, single-writer discipline.
- Scheduling and backoff, using the existing refresh orchestrator.
- Device-code fallback, operator-approved.
- Sealing of operator-provided TOTP seeds via `ah credentials 2fa`.
- The plug-in protocol (§ Unattended Re-Login Driver Interface), its conformance tests, and a
  fake driver used only as a protocol test double.

### DEFERRED-OUT-OF-BAND (specified here as interface only; not built, not driven)

The following are excluded from this build and must not be implemented in this campaign:

- **Automated submission of authentication factors** to any login form or auth endpoint.
  This covers typing a password or TOTP code, a programmatic WebAuthn assertion, and any
  headless credential POST. It is the job of the out-of-band driver, which consumes the
  interface in § Unattended Re-Login Driver Interface.
- **Browser credential-store extraction.**
- **Driving OpenAI's security-settings UI** to create, register or remove a factor. The
  operator creates factors at OpenAI by hand and provides the resulting material to AH.

Existing code that matches the excluded class is recorded in § Existing Code in Conflict with
the Boundary. It is not changed by this document.

## Mechanism (grounded in `third-party/codex/codex-rs/login`)

| Item                      | Value                                                                                                                                                                        | Source                                                                   |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------ |
| Refresh endpoint          | `https://auth.openai.com/oauth/token`                                                                                                                                        | `auth/manager.rs:213` (`REFRESH_TOKEN_URL`)                              |
| Refresh endpoint override | env `CODEX_REFRESH_TOKEN_URL_OVERRIDE`                                                                                                                                       | `auth/manager.rs:215`                                                    |
| Client id                 | `app_EMoamEEZ73f0CkXaXp7hrann` (public client, `client_auth=none`)                                                                                                           | `auth/manager.rs:1721` (`CLIENT_ID`)                                     |
| Client id override        | env `CODEX_APP_SERVER_LOGIN_CLIENT_ID`                                                                                                                                       | `auth/manager.rs:217`                                                    |
| Refresh body              | JSON: `grant_type=refresh_token`, `client_id`, `refresh_token`, optional `refresh_reason`                                                                                    | `oauth/client.rs:95-110`, `auth/manager.rs:1640` (`TokenEncoding::Json`) |
| Refresh response          | `access_token`, optional `id_token`, optional rotated `refresh_token`, `expires_in`                                                                                          | `auth/manager.rs:1714` (`RefreshResponse`)                               |
| Proactive trigger A       | access token `exp` within 5 min                                                                                                                                              | `auth/manager.rs:205`, `:3030-3047`                                      |
| Proactive trigger B       | `last_refresh` older than 8 days                                                                                                                                             | `auth/manager.rs:204`, `:3046`                                           |
| Persist                   | `id_token` parsed to claims when present; `refresh_token` replaced when present; `last_refresh` set to now                                                                   | `auth/manager.rs:1601-1625`                                              |
| Rejection classes         | `refresh_token_expired` → Expired, `refresh_token_reused` → Exhausted, `refresh_token_invalidated` → Revoked, `invalid_grant` 400 or HTTP 401 → permanent; other → transient | `auth/manager.rs:1660-1710`                                              |
| Claims                    | `chatgpt_plan_type`, `chatgpt_account_id`, `exp`, `email` from the id_token                                                                                                  | `token_data.rs:31-40`, `:86-120`                                         |
| Device code               | `POST {issuer}/api/accounts/deviceauth/usercode`; verification URL `{issuer}/codex/device`; poll `POST {issuer}/api/accounts/deviceauth/token` (15-minute cap)               | `device_code_auth.rs:68`, `:103-110`, `:166-206`                         |
| Device code exchange      | `{issuer}/oauth/token`, `authorization_code` with PKCE and `redirect_uri={issuer}/deviceauth/callback`                                                                       | `device_code_auth.rs:221-229`, `server.rs:711-719`                       |

The rotated refresh token is the security-critical part. Using an old refresh token after
rotation is treated as reuse, and reuse revokes the token family (CRED-AREQ6). Every design
choice below follows from that.

## Requirements

### CXR-AREQ1: Refresh a stored Codex account without browser or form automation

`ah credentials refresh <codex-account>` renews the access token with the `refresh_token`
grant and no browser, no password and no factor. It writes the result back to the custody
record. Observable: against the hermetic mock token server (set via
`CODEX_REFRESH_TOKEN_URL_OVERRIDE`), the command rewrites the record with a new access token,
a rotated refresh token, and new `last_refresh`, and exits 0.

### CXR-AREQ2: Idempotent and single-writer

Running refresh twice in a row performs at most one network refresh. A refresh that finds the
access token fresh and `last_refresh` recent is a no-op. Only one executor may hold the refresh
authority for an account at a time (§ Single Refresher). Observable: concurrent refresh
invocations produce one upstream request and one generation bump.

### CXR-AREQ3: No loss of a rotated refresh token

If the process dies after the upstream returns a rotated refresh token and before the custody
write commits, the new token is still recoverable. Observable: fault-injected crash between
response and commit leaves a pending record that the next refresh applies, and the old token is
never used again.

### CXR-AREQ4: Scheduled, proactive refresh with backoff

The daemon refresh orchestrator refreshes a Codex account before its access token expires and
at the 8-day floor, with the account's jittered backoff on transient failure. Observable: the
account's urgency moves to `Expiring` ahead of `exp`, a refresh runs, and urgency returns to
`Healthy`.

### CXR-AREQ5: Entitlement follows the id_token

Each refresh that returns an id_token updates the stored `plan` from `chatgpt_plan_type` and
records `entitlement_checked_at`. A plan change emits an entitlement-changed event. Account
selection reads the updated plan at its next decision (cross-reference § Entitlement Linkage).

### CXR-AREQ6: Device-code fallback, operator-approved

When the refresh token is rejected permanently, the account moves to `NeedsReauth`. The
operator may run `ah credentials reauth <codex-account> --method codex-device`. AH prints the
verification URL and user code, polls, and on approval exchanges the code. The operator
performs all human steps. AH never submits a credential.

### CXR-AREQ7: Factor sealing, operator-provided only

`ah credentials 2fa add-totp` seals an operator-provided TOTP seed as a sealed vault object, with decryption audited under the `SecretTier::TwoFactor` label.
The seed is read from stdin or a prompt, never from argv. Passkey import is specified but
deferred (§ Factors). Observable: the seed never appears in argv, logs, list output or
`--json` output.

### CXR-AREQ8: Plug-in interface for an out-of-band driver

AH defines a versioned protocol by which an external driver can obtain fresh Codex tokens for
an account and hand them back to AH for a validated, generation-checked commit. AH ships no
driver. Observable: a conformance suite runs a fake driver and exercises every exit code and
every validation rule.

## Custody Record

The Codex account is one sealed record in the custody store, which is the local credential
registry and the vault object synced to the high-mem-server LLM-proxy store. The logical shape
is:

```text
codex-account/v1
  account            agent-harbor account name, e.g. "codex-work"
  account_id         chatgpt_account_id; the refresh MUST NOT change it
  plan               chatgpt_plan_type (raw); updated per CXR-AREQ5
  entitlement_checked_at  RFC 3339, last id_token-backed check
  generation         u64; compare-and-swap counter, incremented on every commit
  last_refresh       RFC 3339, same meaning as auth.json last_refresh
  access_expires_at  RFC 3339, from access_token exp
  tokens             { id_token, access_token, refresh_token }   (sealed)
  state              Healthy | Expiring | NeedsReauth | Suspect
  refresh_family     opaque id, assigned at first login, carried across rotations
```

The layout is compatible with Codex's own `auth.json` (`tokens` plus `last_refresh`) so the
same record can materialise into an AH-managed Codex home.

Factors are **separate** records, one per `(account, label)`, stored as sealed vault objects, audited under the `SecretTier::TwoFactor` label, and never inlined in the account record:

```text
codex-factor/v1
  account   codex-account name
  label     operator-chosen, e.g. "totp-phone"
  kind      totp | passkey
  secret    sealed (TOTP seed or passkey private key)
  created   RFC 3339
```

### Tier label

`SecretTier` is defined in `crates/ah-authenticator/src/audit.rs`. It labels audit events and
nothing else: the vault and sync do not read it, and it does not change where a record is stored,
who can read it, or how it is sealed. The Codex custody record and the factor records are sealed
like any vault service credential. Stronger protection, if wanted, is a separate decision and a
separate vault change, not something this label provides.

Rule: no field of either record is ever rendered, logged or transmitted in plaintext. This
extends the existing never-render-secret invariant (CRED-AREQ1).

## Single Refresher

The `refresh_token` rotates, so two executors refreshing the same family revoke each other.
Therefore:

- Each Codex account has exactly one **authorised refresher**, a host recorded on the account.
  It is the only place that calls the token endpoint for that account.
- Other copies of the account (replicas on other executors) are read-only. They receive
  refreshed tokens through sync. A replica that needs a fresh token asks the refresher, or it
  reports `NeedsAttention`.
- The existing `ah credentials share --refresher` provenance is the mechanism. Rotating tokens
  remain opt-in to sync (CRED-AREQ6, `--include-rotating`), and a replica never refreshes
  on its own.
- **No automatic lease takeover.** If the refresher is unreachable, the operator reassigns it
  explicitly (`ah credentials share --refresher <host>`). A stale lease must not be taken over
  by a second live host, because that re-creates the reuse race.

**Open question O1** (§ Open Questions) asks which host is the refresher. The recommendation
is the always-on high-mem server.

## Refresh Algorithm

`refresh(account, force)`:

1. Load the record at `generation = G`. If the host is not the authorised refresher, stop and
   report `ReplicaReadOnly`.
2. Check for a pending record (§ Write-Ahead). If one exists, apply it first (CXR-AREQ3)
   and return.
3. Decide need. Refresh if `force`, or if `access_expires_at` is within the lead window
   (default 30 min, see O4), or if `last_refresh` is older than 8 days. Otherwise return
   `Fresh` (CXR-AREQ2).
4. POST `{refresh_endpoint}` with JSON `{grant_type: "refresh_token", client_id,
refresh_token}`. Do not send `refresh_reason` unless the refresh is forced by the operator.
   Use a bounded timeout. Never retry a request that the server might have processed.
5. On HTTP success, validate: `access_token` non-empty; if `token_type` is present it must be
   `bearer`; if `id_token` is present it must parse, and its `chatgpt_account_id` must equal
   the record's `account_id`. A mismatch is a hard error. Refuse account switching.
6. Build the new record. Keep the old `refresh_token` only if the response omits a rotated one,
   and mark the record `Suspect`, because a non-rotating response is unexpected under rotation.
   If `id_token` is absent, keep `plan` and do not update `entitlement_checked_at`.
7. Write-ahead commit (§ Write-Ahead). Only after that does the in-memory record change.
8. Emit a `codex.refresh` audit event with the outcome, the generation and the
   `refresh_family` id. Never include a token value.

### Error Handling

| Upstream outcome                                                                        | Action                                                                           | State                               |
| --------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- | ----------------------------------- |
| HTTP 200                                                                                | Commit (step 5 to 7)                                                             | `Healthy`                           |
| `refresh_token_expired`, `refresh_token_invalidated`, `invalid_grant` (400) or HTTP 401 | Stop. Do not retry.                                                              | `NeedsReauth`, durable notification |
| `refresh_token_reused`                                                                  | Stop. Do not retry. Mark the family suspect. A replica may have spent the token. | `Suspect`, durable notification     |
| Transport error or HTTP 5xx                                                             | Retry with backoff, bounded. The token is unchanged.                             | `Expiring`                          |
| Unparseable 200 or invalid claims                                                       | Stop. Do not commit.                                                             | `Suspect`                           |

A rejected refresh token is never replayed. Replay can revoke the whole family on reuse
detection.

### Write-Ahead

Before the in-memory record changes, the new record is written as `pending` at generation
`G+1`, sealed, with the old generation recorded. The commit is then a compare-and-swap:
the store moves from `G` to `G+1` only if its current generation is still `G`, after which the
pending record is removed. On startup and on every refresh, a pending record whose
`expected_generation` matches the current generation is applied. A pending record that does not
match is discarded and logged.

## Scheduling

The refresh orchestrator (`crates/ah-credentials/src/refresh.rs`, `compute_refresh_urgency`,
`RefreshOrchestrator`) already computes per-`(agent, account, executor)` urgency and runs a
caller-supplied recovery action. The Codex path adds:

- an urgency input from `access_expires_at` and the 8-day floor (CXR-AREQ4), with the lead
  window from configuration;
- a recovery action that calls the § Refresh Algorithm, not the browser login flow;
- for `NeedsReauth`, the existing durable notification route, which names the
  device-code command;
- observers (non-authorised hosts) never call the token endpoint, which keeps the
  single-refresher rule.

Backoff is per account and capped. After a fixed number of consecutive transient failures the
account moves to `NeedsAttention`, and no further automatic attempts are made until the
operator acts.

## Device-Code Fallback

Used only for `NeedsReauth` (CXR-AREQ6). The sequence follows the Codex source:

1. Request a user code: `POST {issuer}/api/accounts/deviceauth/usercode`, with the client id.
2. Print the verification URL `{issuer}/codex/device` and the user code. The operator opens
   the page and signs in as usual. This is a human action.
3. Poll `POST {issuer}/api/accounts/deviceauth/token` at the server-given interval, with a
   15-minute cap. The poll body carries the device auth id and the user code. It is not a
   credential.
4. On approval, the response carries an authorization code and PKCE verifier. Exchange them at
   `{issuer}/oauth/token` with `redirect_uri={issuer}/deviceauth/callback`.
5. Validate exactly as § Refresh Algorithm step 5. The account id must match the record.
   The forced workspace id, if configured, must match.
6. Commit through the same write-ahead path. The `refresh_family` is re-minted and recorded,
   because this is a new login.

## Entitlement Linkage

The stored `plan` drives account selection. The selection policy is in
[Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy)
and in `crates/ah-credentials/src/selection.rs`. This document does not restate it.

Rules:

- The plan is updated from `chatgpt_plan_type` on every refresh that carries an id_token.
- A downgrade (for example `pro` to `plus`) emits an entitlement-changed event and
  invalidates any cached selection decision for that account.
- Plan values are not hard-coded. Unknown values are stored raw, as `PlanType::Unknown` does
  in `token_data.rs`.
- A refresh without an id_token leaves the plan alone and reports
  `entitlement_checked_at` as stale. Selection may down-weight a stale plan. It must not treat
  an unknown plan as unlimited.

## Factors

### TOTP (BUILD)

- `ah credentials 2fa add-totp <account> [--label]` reads the base32 seed from stdin, or from
  a no-echo prompt. The existing `--secret <BASE32>` flag is retained for backwards
  compatibility only and emits a deprecation warning. It is removed in a later milestone
  (O5), because a seed on argv leaks through shell history and process listings.
- Validation is structural: base32 decodes, length is in the accepted range, and the label is
  unique for the account. The validator never prints a code.
- Sealing uses the vault's sealing like any service credential. Each decryption writes an audit row, labelled `SecretTier::TwoFactor`, through the
  existing audit path, which carries no secret material.
- Enrolling the seed at OpenAI is the operator's manual step. AH only captures the result.

### Passkey (DEFERRED)

Sealing an AH-generated passkey for Codex is **not** approved by this document. Two blockers:

- Creating a passkey at OpenAI, and asserting one, are automated WebAuthn interactions with
  the provider's security surface. Those are excluded (§ Scope).
- Whether OpenAI accepts a non-attested software passkey as a login factor is unverified.

Until the operator resolves O3, `ah credentials 2fa add-passkey` for Codex is rejected with a
message that names this section.

## Unattended Re-Login Driver Interface

This is the contract an out-of-band driver implements. It is the only point where unattended
re-login plugs in. AH does not contain a driver, and no driver is built in this campaign.

### Process model

- AH runs the configured driver as a child process,
  `credentials.codex.relogin-driver = "<absolute path>"`. The path is recorded in config and
  never taken from a request.
- AH writes one JSON request to the driver's stdin and reads one JSON result from its stdout.
  Diagnostics go to stderr, and AH never logs them verbatim (they are redacted first).
- The child receives a scrubbed environment. It gets no vault passphrase, no AH tokens and no
  inherited credential variables. Its network is limited to the issuer host.
- Deadline: AH kills the child after the request's `deadline`.

### Request (AH to driver), `ah.codex-relogin.v1`

```json
{
  "protocol": "ah.codex-relogin.v1",
  "account": "codex-work",
  "expected_account_id": "<chatgpt_account_id>",
  "expected_generation": 7,
  "issuer": "https://auth.openai.com",
  "client_id": "app_EMoamEEZ73f0CkXaXp7hrann",
  "redirect_uri": "<issuer-registered redirect>",
  "scopes": "<as the Codex login uses>",
  "state": "<random, single-use, generated by AH>",
  "deadline": "<RFC 3339>",
  "factors": [{ "label": "totp-phone", "kind": "totp", "handle": "<single-use capability>" }]
}
```

- The driver generates the PKCE verifier and challenge itself. The verifier never leaves the
  driver. AH supplies `state` and checks it on return.
- `factors[].handle` is a single-use, short-lived capability. Redeeming it is the only way to
  read the factor. Each redemption is audited, and the driver never receives the sealed blob
  or the passphrase. Submission of the factor to the provider is the driver's own act, outside
  this specification.

### Result (driver to AH)

```json
{
  "protocol": "ah.codex-relogin.v1",
  "status": "ok",
  "state": "<echo of request state>",
  "tokens": {
    "id_token": "<jwt>",
    "access_token": "<jwt>",
    "refresh_token": "<opaque>",
    "account_id": "<chatgpt_account_id>"
  }
}
```

| Exit code           | Meaning                                                            | AH action                                        |
| ------------------- | ------------------------------------------------------------------ | ------------------------------------------------ |
| 0 with `status: ok` | Tokens returned                                                    | Validate, then write-ahead commit                |
| 10                  | Human step needed (for example, a factor the driver does not hold) | Raise a `LoginRequest`; account to `NeedsReauth` |
| 11                  | Factor rejected by the provider                                    | Account to `NeedsReauth`; no retry; notify       |
| 12                  | Transient                                                          | Back off as § Scheduling                         |
| 13                  | Unsupported request or protocol version                            | Error; no retry                                  |
| other, or timeout   | Failure                                                            | Treat as 12; kill on deadline                    |

### AH validation before commit

AH rejects the result, and commits nothing, unless all of these hold:

- `protocol` matches, `state` matches the request, and `status` is `ok`.
- `tokens.account_id` equals `expected_account_id`, and the id_token's `chatgpt_account_id`
  equals it too.
- The id_token parses and `access_token` is a non-empty JWT.
- `expected_generation` equals the current generation. Otherwise the result is stale and is
  discarded. This is the fence against a late driver overwriting a newer refresh.
- The output contains no fields beyond the schema.

The commit then follows § Write-Ahead. A `refresh_family` is re-minted, because the result
came from a new login.

### Conformance

A conformance suite exercises every exit code, every validation rule, deadline kill, stale
generation rejection and state mismatch. It runs a **fake driver** (a scripted child process).
The fake is a justified test double: it sits on the process boundary, and the real driver is
out of band. The test file's header states this justification, per the mock policy.

## Existing Code in Conflict with the Boundary

These paths exist in the current tree. This document does not change them. They are recorded
in `issues/` (see the accompanying issue) for an operator decision.

- `crates/ah-cli/src/credentials/refresh_adapter.rs`: `CodexAdapter` (and `ClaudeAdapter`,
  `CursorAdapter`, `GeminiAdapter`) drive the provider login page through AMPA primitives. The
  adapter `type_with_cadence`s the username and password into the form and clicks submit. That
  is the excluded class.
- `crates/ah-credentials/src/login_driver.rs`: `ClaudeSetupTokenAdapter` and `login_and_store`
  / `relogin_recover` submit identity credentials through `submit_form`, and answer
  challenges.
- `crates/ah-credentials/src/two_factor.rs`: `VaultFactorAuthenticator` generates codes and
  supplies them into challenges automatically.

Proposed handling, pending O2: the Codex refresh path must not route through `CodexAdapter`
or `web_reauth`. Those paths are disabled for Codex by configuration. Removal is a separate
decision.

## Open Questions

- **O1. Single refresher.** Which host is the authorised refresher for each Codex account?
  Recommendation: the high-mem server, which is always on. The local store then becomes a
  replica.
- **O2. Existing form-submission paths.** Approve disabling `CodexAdapter`, `web_reauth` and
  the automatic challenge answering for Codex, and scheduling removal? Recommendation: yes,
  disable for Codex now; decide on removal and on `ClaudeSetupTokenAdapter` separately.
- **O3. Passkey.** Defer passkey sealing for Codex entirely until OpenAI's acceptance is
  verified by the operator? Recommendation: yes.
- **O4. Lead window.** Default proactive refresh lead of 30 minutes, against the Codex source's
  5-minute floor. Accept 30 minutes?
- **O5. Argv secrets.** Approve removing `--secret <BASE32>` from `2fa add-totp` in a later
  milestone, after a deprecation release?
- **O6. Requirement IDs.** The brief cites `CRED-SEL` and `MAS-AREQ6`. Neither ID exists in
  this tree. The closest source is
  [Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy),
  and `RAR-AREQ6` is a different requirement (session-to-account association). Confirm the
  intended cross-reference.
  _Resolved 2026-10-27 (M3): `MAS-AREQ6` exists on `agents` in `Credentials-Management.md`
  (`[status:proposed]`); `CRED-SEL` is a design label, not a requirement set. See M3 gap 7._
- **O7. Landing.** This spec is pushed to `codex-refresh`. Land it on `agents` after approval,
  or keep it on the feature branch until the milestones start?

## Proposed Milestones (after approval only)

| Milestone | Scope                                                                                                                                              | Requirements         |
| --------- | -------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------- |
| M1        | `codex-account/v1` record, generation CAS, write-ahead pending record, authorised-refresher check. No network.                                     | CXR-AREQ2, CXR-AREQ3 |
| M2        | Refresh grant (JSON), error taxonomy, validation, `ah credentials refresh` for Codex, hermetic tests against the mock token server.                | CXR-AREQ1, CXR-AREQ2 |
| M3        | Entitlement propagation, plan-changed event, selection invalidation.                                                                               | CXR-AREQ5            |
| M4        | Scheduler urgency input, backoff, `NeedsAttention`, durable notification.                                                                          | CXR-AREQ4            |
| M5        | Device-code fallback, `reauth --method codex-device`, operator-approved.                                                                           | CXR-AREQ6            |
| M6        | TOTP sealing: stdin input, deprecation of `--secret`, audit checks. Passkey stays deferred.                                                        | CXR-AREQ7            |
| M7        | Driver protocol `ah.codex-relogin.v1`, validation, fence, conformance suite with a fake driver. No driver shipped.                                 | CXR-AREQ8            |
| M8        | Runbook for a user machine (`ah credentials refresh <codex-account>`, factor sealing, device-code fallback). Live check on the operator's machine. | Deliverable 6        |

M0, the O2 disablement for Codex, is a precondition for M2. It needs approval first.

### M2 as built

- **Protocol and state machine:** `crates/ah-credentials/src/codex_oauth.rs` (grant, error
  taxonomy, validation, claims) and `codex_refresh.rs` (due check, no-replay rules, write-ahead
  commit). Hermetic tests in `crates/ah-credentials/tests/codex_refresh_m2.rs` use a loopback
  token server.
- **Custody:** `CodexRecordStore` is generic over a `RecordSlots` backend. Files back it in
  `ah-credentials`. The vault backs it in `crates/ah-cli/src/credentials/codex_refresh.rs`:
  the record is the service object `svc_<account>_codex-oauth`, and the pending write-ahead
  record is `svc_<account>_codex-oauth-pending`. Both go through the vault sync ledger.
- **Registry copy:** after each rotation, the registry's `auth.json` payload is rewritten, so
  the local copy never keeps a spent refresh token.
- **Config:** `credentials.codex.form-automation` (default off, O2) and
  `credentials.codex.host-id` (this executor's identity; the adopting host becomes the
  authorised refresher).
- **O2 gates:** enforced by `guard_form_login` in `run_refresh`, `run_remote_refresh` and
  `reauth --method web`. `ah credentials refresh` routes a Codex account to the OAuth path and
  refuses `--mode web`. `CodexAdapter` and `web_reauth` remain in the tree (not removed).
  No production code builds an `AutonomyPolicy`, so automatic 2FA answering has no live Codex
  path today; the gate covers credential typing.

#### Decisions made during the build (deviations from the text above)

1. **`SecretTier::TwoFactor`.** The vault has no tier concept. `SecretTier` labels audit events
   only, and sync does not read it. The Codex record is sealed by the vault as a service object,
   the same way as any other service credential, and the tier is not enforced at storage. Recorded
   in `issues/2026-10-26-the-two-factor-store-documents-a-sync-it-does-not-perform.org`.
2. **Host identity** is the configured `credentials.codex.host-id`, not a hostname.
3. **`--force`** was added to `ah credentials refresh` (CXR-AREQ2 testing).
4. **Vault passphrase** comes from `--vault-passphrase` or `AH_VAULT_PASSPHRASE`. M2 has no
   interactive prompt.
5. **id_token signature is not verified.** The claims come over the TLS-authenticated response
   (see `codex_oauth.rs` module docs).

#### Live steps still needed (NEEDS-LIVE)

- Set `credentials.codex.host-id` on the high-mem server, run `ah credentials refresh <codex-account>`
  there to adopt the login, then run `ah credentials push --server <name>`. The other copy pulls
  the record and cannot refresh, because it is not the authorised refresher.
- Confirm the vault sync carries the `svc_…codex-oauth` object end to end against the live server.
  The hermetic tests cover the ledger entry, not the wire.

### M3 as built (entitlement gate, aligned to the Credentials-Management contract)

M3 implements the entitlement contract in `specs/Credentials-Management.md` (§ Multi-Account
Selection Policy, § Entitlement gating, rule 0 of § Integration into selection). It does not
create a parallel selection surface.

- **Fact and classification:** `crates/ah-credentials/src/entitlement.rs`. The states
  (`entitled`, `entitled_last_known`, `not_entitled`, `not_entitled_last_known`, `unknown`,
  `not_gated`), the freshness bands (A = 24 h, A + G = 72 h, measured from `as_of`), the reasons
  vocabulary and the fail-closed rule follow the spec text.
- **Source of `as_of`:** the id token's `iat` (`IdClaims::issued_at`), used at adoption and on
  every refresh. The telemetry records it as `plan_observed_at`.
- **Downgrade and upgrade detection:** `HealthTelemetry::observe_plan_tier` moves a changed plan
  to `previous_plan_tier` and stamps `plan_changed_at`. The verify path, the usage path and the
  Codex refresh all write through it. The Codex refresh records the plan through
  `AccountRegistry::update_telemetry`.
- **Gate:** `gate_accounts` runs in `select_credential_with_load`, before the repository policy
  and any scoring, as rule 0 requires. It returns `NoEntitledAccount` when enforcement leaves
  nothing, so a launch never falls through silently.
- **Mode:** `credentials.entitlement.mode` = `off`, `advise` or `enforce`. The default is
  `advise` (OD-22 proposes it; OD-4 keeps Codex there). Under `advise` nothing changes, and the
  exclusions are logged.
- **Scope:** Codex only. Other providers report `not_gated`, as the spec allows where no signal
  or catalog row exists.

#### Gaps flagged, not invented around

1. **Catalog unverified.** All three Codex rows (`free`, `plus`, `pro`) are the spec's fixture
   with `verified = false`. The spec's research section disputes the `free` row. Confirm before
   setting `enforce`.
2. **Operator decisions pending.** OD-16..OD-27 are "proposed — pending operator". The default
   mode, the `unknown` handling and the interactive relaxations below all depend on them.
3. **`unknown` is always excluded under `enforce`.** The spec's interactive relaxations are not
   built: the no-terminal use of a last-known `unknown` account (CM § Entitlement gating), the
   operator prompt and the `EntitlementOverride` path (OD-20). An interactive launch with only
   `unknown` accounts therefore fails closed with the reason, and nothing is offered.
4. **Not built:** `observed_denial` (a provider answer that denies the plan outranks the label),
   `entitlement_contradiction`, `entitlement_lost` (OD-21), `no_entitled_account` as the kind in
   the proxy's 409 (OD-24), the detection-bound scheduler for D = 6 h, the `ah credentials status`
   display of exclusions, and the audit event per exclusion-set change.
5. **Selection surfaces outside the main path:** `select_permitted_fallback` in `selection.rs`
   does not run the gate yet. Only `select_credential_with_load` does.
6. **Record scope:** the spec's fact is keyed `(org_id, account_id, device_id)`, and question 48
   is open. M3 keeps one fact per registry account, in its telemetry.
7. **`CRED-SEL`** is not a requirement set in the spec. It is a design label that
   `Account-Limits-Dashboard.md` uses to link the refresh cadence to the selection decisions of
   `Credentials-Management.md`. The contract implemented here is `MAS-AREQ6` and the entitlement
   design section of `Credentials-Management.md`. `MAS-AREQ6` is still `[status:proposed]`.
8. **Plan label alphabet.** The spec's `^[a-z][a-z0-9_-]{0,31}$` rule is applied. The existing
   `plausible_plan_name` in `account_limits/facts.rs` allows a leading digit, so such a label is
   `unreadable` here. That is a conflict to resolve in the account-limits code.
9. **Refresh cadence.** M3 gives the gate a fact that updates on each refresh. The refresh runs
   on demand until the M4 scheduler exists, so the six-hour bound is not yet met by the code.

### M4 as built (refresh scheduler)

- **Scheduler:** `crates/ah-credentials/src/codex_schedule.rs`. `CodexScheduler::tick` runs
  `refresh_account` over the given accounts and reports one `TickEvent` per account. Its only
  state is per-account transient backoff: the base is one minute, it doubles per failure, and it
  is capped at thirty minutes. After five consecutive transient failures the account needs an
  operator (`NeedsAttention`), and automatic attempts stop. `NeedsReauth` and `Suspect` stop
  automatic attempts too. Their state is durable in the custody record.
- **Lead window:** the 30-minute lead from O4 is the default `RefreshPolicy`, so a token is
  refreshed when it has less than thirty minutes left.
- **Six-hour bound:** `validate_tick_interval` refuses a tick longer than `D` (6 h). The daemon's
  sync interval carries the tick, and `start_if_enrolled` warns when that interval is longer
  than `D`.
- **Daemon hook:** `run_codex_pass` in `crates/ah-cli/src/daemon/vault_sync_startup.rs` runs after
  each successful background sync pass, on the same unlocked vault instance. It is skipped when
  the vault is locked, when `credentials.codex.host-id` is not set, or when there is no Codex
  account. The scheduler lives in the closure created once per spawn, so backoff persists
  across passes.
- **Registry mirror:** `mirror_rotation` is shared by the manual refresh and the tick. A
  committed rotation rewrites the registry `auth.json` copy, and records the plan in the account
  telemetry, which the entitlement gate reads.
- **Tests:** `crates/ah-credentials/tests/codex_schedule_m4.rs` (seven hermetic cases with a
  loopback token server and pinned request counts) and `crates/ah-cli/tests/codex_tick_m4.rs`
  (the tick over a real vault and registry, which returns the vault unlocked and sends nothing
  for a fresh token).

#### Gaps and live steps

1. **Backoff is in memory.** A daemon restart clears transient-failure counts, so an account
   that was failing gets fresh attempts. `NeedsReauth` and `Suspect` are durable.
2. **The durable operator notification is not wired.** The orchestrator's `Notification` is an
   in-memory struct, and no durable notification route was located for this path. A
   `NeedsReauth` or `NeedsAttention` result is returned as a `TickEvent` and logged. It is not
   yet surfaced to the operator where it survives a restart.
3. **Encrypted registry accounts cannot be mirrored by the daemon.** The tick has no registry
   passphrase, so the mirror of an encrypted Codex account fails, and the failure is logged. The
   custody record is still committed.
4. **The tick uses the sync interval** (`resolve_sync_interval`), so the effective cadence is
   whatever that interval is set to. The bound check is a warning, not a refusal, at startup.
5. **Not built:** the M5 device-code fallback (`reauth --method codex-device`). A `NeedsReauth`
   account is refused until then, with that message.

NEEDS-LIVE (not verifiable hermetically):

- On the high-mem server, confirm the daemon's background sync actually runs the Codex tick
  (debug event `codex refresh tick`), with the vault unlocked from `AH_VAULT_PASSPHRASE` or the
  keystore, and that the access token is refreshed inside the lead window.
- Confirm the M2 adoption step on that host (already NEEDS-LIVE from M2).
- Confirm the Codex catalog rows against the providers (M3 gap 1) before `enforce` is set.
- Decide how the operator is told about `NeedsReauth` and `NeedsAttention` (gap 2).

### M5 as built (device-code re-login)

- **Protocol:** `crates/ah-credentials/src/codex_device.rs`, following the Codex CLI device flow:
  usercode (JSON), poll (403 or 404 is pending, 200 returns the approved code and PKCE verifier),
  and a form-encoded `authorization_code` exchange. The issuer is the origin of the token endpoint,
  so production uses `https://auth.openai.com`, and tests use loopback.
- **Only path to NeedsReauth recovery:** `relogin_with_device_code` runs only for a record in
  `needs-reauth`, from the authorised refresher. Any other state is refused with no request sent.
- **Commit:** the new login mints a new refresh family (`commit_new_login`), and goes through the
  same generation compare-and-swap. A record that moved while the operator was approving is not
  overwritten (`Superseded`).
- **Operator step:** `ah credentials reauth <codex-account> --method codex-device` prints the
  verification URL and user code to stderr and waits up to 15 minutes. AH types no code, password
  or factor into any page, signs no WebAuthn assertion, and drives no provider UI.
- **Tests:** `crates/ah-credentials/tests/codex_device_m5.rs` (six hermetic cases with pinned request
  counts: success with re-keyed family, healthy account refused with zero requests, replica refused,
  expiry commits nothing, account mismatch refused, and a record that moved during approval).
- **Not built:** the CLI path itself has no hermetic test (the library tests cover the protocol).
  `ah credentials refresh --mode codex-device` is refused by design.

### Notification routing

Account-needs-attention is not routed through a new notification subsystem. Two existing surfaces
are the intended route, and neither is built from this branch: the account-limits dashboard per-account
state, and the opt-in breakage telemetry. Both need decisions in another campaign. See
`issues/2026-10-27-codex-needs-attention-has-no-dashboard-state-or-durable-route.org`. A dedicated
durable operator notification is a documented follow-up.

### M6 as built (operator TOTP factors, storage only)

- **Scope:** Codex accounts only. `ah credentials 2fa add-totp <codex-account>` reads the Base32 seed
  from stdin (`--secret` still works, with a deprecation warning; removal is scheduled for a later
  release, per O5). Passkeys are refused for Codex (O3).
- **Storage:** the seed is a sealed vault service object `codex-totp-<label>`, and the label index
  is `codex-totp-index`. Both are in the vault sync ledger, so the high-mem store receives them.
  Listing reads only the index, so no seed is decrypted to list. The validator is the authenticator
  crate's own Base32 decoder.
- **Fixes the earlier defect for Codex:** the older `2fa` store writes under `keys/`, which sync does
  not read (`issues/2026-10-26-the-two-factor-store-documents-a-sync-it-does-not-perform.org`). The
  Codex path does not use that store. Non-Codex accounts are unchanged.
- **Not built, on purpose:** no code generation, no code submission, no provider UI, and no unattended
  use of the factor. Whether it may ever be used is recorded as a NEEDS-DECISION issue
  (`issues/2026-10-27-needs-decision-whether-a-stored-codex-totp-factor-may-drive-unattended-login.org`).
- **Tests:** `crates/ah-cli/tests/codex_totp_m6.rs` (seven cases over a real vault: sealed and synced,
  never plaintext on disk, duplicate refused without overwrite, invalid seed writes nothing, wrong
  passphrase refused, removal clears index and seed, unknown removal refused) and
  `crates/ah-credentials/src/codex_factor.rs` unit tests (six).
- **Gap:** the seed is read from stdin, and there is no no-echo prompt. The codebase has none, so on a
  terminal the seed is echoed. Piping it in avoids that.

### M7 driver protocol (alignment before implementation)

The protocol is the one in § Unattended Re-Login Driver Interface (`ah.codex-relogin.v1`). M7 builds
the AH side of it and a fake driver for tests. It does not build a driver.

- **Settled, built:** the request and result shapes; exit-code classes 0, 10, 11, 12, 13 and other;
  a deadline that kills the child; a scrubbed child environment: no inherited variables, and one fixed system PATH so the standard tools resolve; an absolute
  driver path that must be a file; stdout capped at 64 KiB; stderr discarded, never logged; and the
  validation before commit (protocol, state echo, status, account id in tokens and id token, schema with
  no extra fields, and a generation fence). A committed driver result mints a new refresh family, as the
  device login does.
- **Not built, NEEDS-DECISION** (`issues/2026-10-27-needs-decision-whether-a-stored-codex-totp-factor-may-drive-unattended-login.org`):
  the `factors[].handle` capability. Redeeming a handle would release a sealed factor to a driver, and that
  depends on the open unattended-use decision. M7 sends factor labels and kinds only, with no handle.
- **Not built, operator-set:** the OAuth `scopes` string. The Codex CLI source does not pin one in the
  paths read so far, so the caller supplies it. A driver is never run without it being set explicitly.
- **Not wired:** `run_relogin_driver` is not called by the daemon tick, and there is no config key for the
  driver path yet. Wiring it is a decision, and it follows the unattended-use NEEDS-DECISION. Until then
  the driver is reachable only from code and tests.
- **Test double:** a scripted `sh` driver, placed on the process boundary the protocol defines. It is the
  only fake, and the real driver is out of band (CXR-AREQ8). The test header states this.

### M8 operator runbook

The end-to-end operator runbook for the campaign, including the one-session live checklist and the AUP
statement, is `docs/guides/Codex-Session-Credential-Refresh-Runbook.md`. The unattended-use question is
still open and is not wired; the runbook says so.

### Boundary gate (applied)

The reconciliation in `issues/2026-10-27-needs-decision-reconcile-m17-enrollment-with-the-codex-hand-made-factor-rule.org` stays the record. No amendment lifts the exclusion. What is in force:

- **Driver gate.** `refuse_openai_provider_drivers` in `crates/ah-credentials/src/enrollment.rs` refuses any automated enrolment (passkey, TOTP, email channel, consent-page token mint) for `chatgpt`, `openai` and `codex`. `perform_enrollment` calls it first, and `ah credentials enroll` calls it right after the intent loads, before any page contract is read.
- **Capability.** `login_capabilities_for` advertises no automated enrolment for the OpenAI entry, which covers codex and openai. Its notice says the factor is created at the provider by hand and sealed with `2fa add-totp`. The default autonomy is `HumanAlways`. The table keys on the provider, so this also applies to the ChatGPT web product, and that scope is flagged for the owner.
- **Reachability.** The M7 driver is reachable only from code. The M5 device-code path is reachable and operator-approved. The M6 seed storage is reachable and operator-supplied.
- **Tests.** `crates/ah-credentials/tests/openai_enrollment_gate_m17.rs` (4 cases, no mocks), and `chatgpt_advertises_no_automated_enrolment` in `crates/ah-rest-server/src/handlers/login.rs`.

### Re-login route policy (`credentials.codex.reauth-policy`)

Adopted as the default for the native re-login review (see
`issues/2026-10-27-...` and the review in the runbook, section 4).

- **Setting.** `credentials.codex.reauth-policy`, one of:
  - `custody-preserving` (default). An account in custody on this host re-logs in only through
    `--method codex-device`. Native `codex login` is refused for it. An account not yet in custody
    may use the native path, and is adopted into custody on its next refresh.
  - `device-only`. Every Codex re-login goes through `--method codex-device`. Native is refused for
    all Codex accounts.
  - Any other value is refused. It is never guessed.
- **Not expressible, on purpose.** Native re-login of an account already in custody. That login would
  create a second live refresh family beside the custody record, and concurrent families can revoke each
  other under refresh-token rotation. No value of this setting turns it on.
- **Scope.** The guard applies to `ah credentials reauth` with the native method, which is also the
  default when `--method` is omitted. Passing `--method native` explicitly takes the same path and the
  same refusal. `--method web` remains refused for Codex under O2, and `refresh` already routes Codex to
  the OAuth grant.
- **Where it sits.** `guard_native_relogin` in `crates/ah-cli/src/credentials/codex_refresh.rs`, which
  calls the pure `native_relogin_decision` in `crates/ah-credentials/src/codex_policy.rs`. The custody
  check reads only whether the custody object exists in this host's vault, so it needs no passphrase and
  works on a synced replica.
- **Tests.** `crates/ah-credentials/src/codex_policy.rs` (5 unit tests) and
  `crates/ah-cli/tests/codex_reauth_policy.rs` (5 integration tests over a real vault).

## Consolidated live steps (run once, on the high-mem server, when the branch is ready to land)

1. **M2 adoption and sync.** Set `credentials.codex.host-id` on the high-mem server, run
   `ah credentials refresh <codex-account>` to adopt the login, then `ah credentials push --server <name>`.
   Confirm the `svc_…codex-oauth` object reaches the server.
2. **M4 tick.** Confirm the daemon background sync runs the Codex tick (debug event
   `codex refresh tick`) with the vault unlocked from `AH_VAULT_PASSPHRASE` or the keystore, and that a
   token refreshes inside the lead window.
3. **Catalog.** Confirm the Codex plan catalog (`free`, `plus`, `pro`) against the providers before
   `credentials.entitlement.mode` is set to `enforce`. The rows are unverified.
4. **M5 browser approval.** Run `ah credentials reauth <codex-account> --method codex-device` on a
   NeedsReauth account, open the printed URL, and approve the code. This is the operator's own act. It
   is the one step that cannot be automated, by the AUP boundary.
5. **M6 factor storage.** Operator creates the TOTP factor at OpenAI by hand, then pipes the seed to
   `ah credentials 2fa add-totp <codex-account>` on the high-mem server. Confirm `2fa list` shows it, and
   that the `codex-totp-index` object reaches the server. AH does not enter or submit any code.
6. **Decision, not a run.** Choose where a rejected token is surfaced durably (the issue above).

## Test Strategy

- Hermetic: mock token server via `CODEX_REFRESH_TOKEN_URL_OVERRIDE` for the refresh grant,
  with recorded fixtures for 200, rotated and non-rotated responses, and each rejection class.
  The mock is justified in the test header as the external provider boundary.
- Real filesystem and real vault for the custody record, lease and write-ahead paths. No mock
  storage.
- Crash-injection test between response and commit (CXR-AREQ3).
- Concurrency test: two refresh invocations, one upstream request (CXR-AREQ2).
- Fake driver for the plug-in protocol (CXR-AREQ8), as described above.
- Never-render-secret tests over CLI output, logs and `--json` for every new command.

## Related Specifications

- [Credential-Automation.md](Credential-Automation.md): the soft/hard model, refresh urgency,
  the factor authenticator.
- [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md): minting and sync.
- [Hard-Credential-Enrollment-and-Transfer.md](Hard-Credential-Enrollment-and-Transfer.md):
  factor enrolment and transfer.
- [CLI/credentials.md](CLI/credentials.md): `refresh`, `reauth`, `2fa`, `share`.
- [Credentials-Management.md](Credentials-Management.md): selection policy.
- Codex source: `third-party/codex/codex-rs/login/src/` (`auth/manager.rs`,
  `oauth/client.rs`, `device_code_auth.rs`, `token_data.rs`, `server.rs`).
