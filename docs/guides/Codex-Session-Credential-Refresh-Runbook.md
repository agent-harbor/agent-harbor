# Codex Session-Credential Refresh: Operator Runbook

Status: operator runbook for the `codex-refresh` campaign (CXR M1–M7). Milestone detail and
requirement IDs are in [specs/Codex-OAuth-Refresh.md](../../specs/Codex-OAuth-Refresh.md).
Where this runbook and that spec disagree, the spec governs.

## 1. What this system does, and what it does not

A stored Codex account is a ChatGPT login. Its access token lasts hours, and its refresh token
rotates on every use. Agent Harbor (AH) keeps that login in a sealed custody record in the vault,
so the high-mem server can refresh it without a browser.

AH does these things:

- **Refreshes the token** with the OAuth `refresh_token` grant, inside a 30-minute lead window, from
  the daemon's background sync (M2, M4).
- **Recovers a dead login** by device-code approval, when the refresh token is rejected (M5).
- **Stores an operator-provided TOTP seed** as a sealed, synced vault object (M6).
- **Defines the driver protocol** `ah.codex-relogin.v1`, through which an out-of-band driver may
  perform a re-login. AH ships no driver (M7).

AH does **not** do these things, and no configuration turns them on:

- It never types a username, password, or code into any provider page.
- It never generates a TOTP code, and never submits one.
- It never signs a WebAuthn or passkey assertion.
- It never drives a provider security or login UI.
- It never sends a credential in a headless POST to a login endpoint.

Every human step, meaning approving a device code in a browser, creating a TOTP factor at the
provider, and running any driver, is an operator act or an out-of-band tool's act.

**Not yet decided, and not wired:** whether a stored Codex TOTP factor may ever be used for
unattended re-login. The decision is recorded in
[issues/2026-10-27-needs-decision-whether-a-stored-codex-totp-factor-may-drive-unattended-login.org](../../issues/2026-10-27-needs-decision-whether-a-stored-codex-totp-factor-may-drive-unattended-login.org).
Until it is decided, **no unattended path uses a stored factor**. Do not assume one exists.

## 2. Configuration

Put this in the credentials section of the host's configuration:

```toml
[credentials.codex]
host-id = "high-mem-server"   # this executor's identity; the authorised refresher
form-automation = false       # keep false: browser form login for Codex stays off (O2)
reauth-policy = "custody-preserving"  # or "device-only"; see section 4

[credentials.entitlement]
mode = "advise"               # off | advise | enforce; see section 6 before changing
```

- **`host-id`** names the one host that refreshes a Codex account. Only that host calls the token
  endpoint. Other copies of the account are read-only, and they receive the refreshed record through
  vault sync. Set it on the host that adopts the login, normally the high-mem server.
- **`form-automation`** must stay `false`. Setting it to `true` re-enables browser form login for
  Codex, which the campaign excludes. Do not set it.
- **`entitlement.mode`** stays `advise` until the Codex plan catalog has been confirmed (section 6).

The daemon's background sync interval comes from `AH_VAULT_SYNC_INTERVAL_SECS`. It must not exceed
21600 seconds (six hours), the detection bound for plan changes. The daemon logs a warning at startup
if it does.

The vault passphrase for these commands is taken from `--vault-passphrase`, else
`AH_VAULT_PASSPHRASE`. The commands do not prompt for it.

## 3. Refresh: `ah credentials refresh <codex-account>` (M2, M4)

```sh
ah credentials refresh codex-work            # refresh only if due
ah credentials refresh codex-work --force    # refresh now, even if the token is fresh
```

On first use the command adopts the login already in the registry into custody, on this host, and
makes this host the authorised refresher. Later runs refresh only when the access token is inside the
30-minute lead window, or the record is more than eight days old since its last refresh.

Each run prints one line with the outcome:

| Outcome             | Meaning                                                           | Operator action                                            |
| ------------------- | ----------------------------------------------------------------- | ---------------------------------------------------------- |
| `fresh`             | Token still valid; nothing sent                                   | None                                                       |
| `refreshed`         | Tokens rotated and committed                                      | None                                                       |
| `recovered-pending` | A rotation from an earlier crash was applied                      | None                                                       |
| `needs-reauth`      | Refresh token rejected                                            | Run section 4                                              |
| `suspect`           | Token family in doubt (reuse detected, or an unexpected response) | Verify the account at OpenAI, then re-login with section 4 |

`needs-reauth` and `suspect` exit non-zero. Do not retry `suspect` in a loop: a refresh that is
replayed against a spent token can revoke the family.

Pass `--json` for machine-readable output.

### The daemon refresh (M4)

On each background sync pass, the daemon also runs a Codex refresh tick over the accounts this host
refreshes. It is skipped when the vault is locked, when `host-id` is not set, or when no Codex account
exists. The tick logs one debug event per account, named `codex refresh tick`.

Backoff for transient failures is one minute, doubling up to thirty minutes. After five consecutive
failures the account needs an operator, and automatic attempts stop.

**Known limits, deliberately recorded:**

- Backoff counts are held in memory. A daemon restart clears them, so a failing account gets fresh
  attempts. `needs-reauth` and `suspect` are stored in the custody record, so they survive a restart.
- A rejected token or an account needing attention is logged and returned as a tick event. It is not
  yet surfaced on the account-limits dashboard or as a durable notification. That route needs a
  decision, recorded in
  [issues/2026-10-27-codex-needs-attention-has-no-dashboard-state-or-durable-route.org](../../issues/2026-10-27-codex-needs-attention-has-no-dashboard-state-or-durable-route.org).
  **Check the logs or `ah credentials refresh` output for `needs-reauth` and `suspect`.**
- An encrypted registry account cannot be mirrored by the daemon, because the tick holds no registry
  passphrase. The custody record still commits. Run `ah credentials refresh` interactively to mirror it.

## 4. Recover a dead login: device-code reauth (M5)

Use this only for an account in `needs-reauth`.

```sh
ah credentials reauth codex-work --method codex-device
```

The command prints a verification URL and a one-time user code to stderr, then waits up to 15 minutes:

```text
Open https://auth.openai.com/codex/device in a browser and enter the code: ABCD-1234
Waiting up to 15 minutes for approval...
```

**The operator does this part, in a browser, signed in as the account owner:**

1. Open the printed URL.
2. Enter the printed code.
3. Approve the sign-in.

AH types nothing in that browser. It only waits for the approval and then exchanges the result.

On approval, the new login is committed under a new refresh family, and the registry copy is updated.
If the record changed while the code was pending (for example, another host committed), the new login
is **not** written. Re-run the command.

Notes:

- `refresh --mode codex-device` is refused by design. Recovery goes through `reauth`.
- `reauth --method web` is refused for Codex, because it is a browser form login.
- `reauth` run without `--method` (or with `--method native`) on a Codex account is governed by
  `credentials.codex.reauth-policy`. The default, `custody-preserving`, refuses the native `codex login`
  path for any account in custody on this host, and tells you to use `--method codex-device`. This keeps
  an adopted account to one token family. `device-only` refuses native for every Codex account. Setting
  `device-only` is the stricter choice if you do not want native re-login at all.
- Replicas refuse. Run this on the authorised refresher host.

## 5. TOTP factor sealing (M6)

Use this only when the operator has created a TOTP factor for the account **at the provider, by hand**,
and holds its Base32 seed. AH stores the seed. It does not create the factor and does not use it.

```sh
# Pipe the seed on stdin. Do not put it on the command line.
printf '%s\n' "$SEED" | ah credentials 2fa add-totp codex-work --label totp
ah credentials 2fa list codex-work
ah credentials 2fa remove codex-work totp
```

- The seed is read from stdin only. The environment variable `AH_TOTP_SECRET` is not read for Codex
  accounts.
- `--secret` still works but prints a deprecation warning. It puts the seed in shell history and the
  process list. It is scheduled for removal in a later release (decision O5). Do not use it.
- Labels are lowercase letters, digits and hyphens, up to 32 characters.
- A duplicate label is refused, and the original seed is kept.
- `list` reads only the index. It never decrypts a seed.
- The seed is stored as a sealed vault object `codex-totp-<label>`, with an index `codex-totp-index`.
  Both sync to other hosts.
- Passkeys are refused for Codex accounts (decision O3).
- On a terminal, the seed is **echoed**: there is no hidden-input prompt in the codebase yet. Piping it
  in avoids that.

Storing a factor does **not** make it usable. See section 1: no unattended path uses it.

## 6. Entitlement gate (M3)

Selection checks each Codex account's plan, read from the id token, before it scores accounts. An
account whose plan does not grant Codex is excluded when the mode is `enforce`.

- The default is `advise`, which reports exclusions and changes nothing.
- **Do not set `enforce` until the catalog is confirmed.** The Codex plan rows (`free`, `plus`, `pro`) are
  the spec's fixture, not verified. The spec's own research disputes the `free` row.
- Exclusions show their reason, for example `entitlement_plan_lacks_agent`.

## 7. Driver protocol `ah.codex-relogin.v1` (M7): for an out-of-band driver

AH does not ship a driver. The protocol is the boundary. A driver is an operator-written or third-party
tool. Its use is an operator act, and it is not wired to the daemon or to any config key.

**Invocation.** AH runs the driver by absolute path, from code that passes the path explicitly. The
path must be absolute and an existing file. The child receives a cleared environment, with one fixed
system `PATH` and nothing else. It gets no AH variable and no token. AH writes one JSON request to the
driver's stdin and reads one JSON result from its stdout. Stdout is capped at 64 KiB. Stderr is discarded.
AH kills the child at the request's deadline.

**Request** (AH to driver). It carries account identity, the expected generation, the issuer, the client
id, the redirect URI, the scope string, a fresh random `state`, a deadline, and factor **labels and kinds
only**. No token and no factor handle is sent.

**Exit codes** (driver to AH):

| Exit                | Meaning                                 | AH's outcome                                   |
| ------------------- | --------------------------------------- | ---------------------------------------------- |
| 0                   | Result on stdout; AH validates it       | Committed, or rejected (see below)             |
| 10                  | A human step is needed                  | Account stays `needs-reauth`                   |
| 11                  | The provider rejected the factor        | Account stays `needs-reauth`; no retry         |
| 12                  | Transient failure                       | Retry later                                    |
| 13                  | Unsupported request or protocol version | Stop                                           |
| other, or a timeout | Failure                                 | Treated as transient; child killed at deadline |

**Result** (exit 0). Exactly these fields, with no others: `protocol` (`ah.codex-relogin.v1`), `status`
(`ok`), `state` (echoing the request), and `tokens` with `id_token`, `access_token`, `refresh_token` and
`account_id`.

**AH validation before commit.** AH commits nothing unless all of these hold:

- the protocol and status match, and `state` equals the request's;
- `tokens.account_id` equals the expected account id, and the id token agrees;
- the id token parses, and the access token is present;
- the result has no fields beyond the schema, and stdout is under the size cap;
- the generation still matches. If the record moved, the result is discarded as stale.

A committed result mints a new refresh family. A rejected result changes nothing.

The driver is only reachable through code today. Nothing in the daemon calls it. Using it for an unattended
re-login depends on the open NEEDS-DECISION in section 1.

## 8. AUP boundary, stated plainly

- AH types no credential, code, or factor into any provider page, in any mode.
- AH generates and submits no TOTP code.
- AH signs no WebAuthn assertion and sends no headless credential POST.
- AH drives no provider security or login UI.
- Device-code approval is performed by the operator in a browser. Creating a TOTP factor at the provider is
  performed by the operator. Running a driver is an operator or out-of-band act.
- The `form-automation` switch for Codex stays `false`. Its code paths are kept but disabled by configuration.

## 9. Consolidated live-verification checklist (one session, high-mem server)

Run these once, on the high-mem server, when the `codex-refresh` branch is ready to land. Each step needs
a human at the keyboard, or a live provider. None can be verified hermetically.

- [ ] **M2 adoption and sync.** Set `credentials.codex.host-id` on the high-mem server. Run
      `ah credentials refresh <codex-account>` to adopt the login. Run `ah credentials push --server <name>`.
      Confirm the `svc_…codex-oauth` object reaches the server, and that a second host reads the record as
      read-only.
- [ ] **M4 tick.** With the vault unlocked from `AH_VAULT_PASSPHRASE` or the OS keystore, confirm the daemon's
      background sync runs the Codex tick (`codex refresh tick` debug event). Confirm a live token refreshes
      inside the 30-minute lead window.
- [ ] **Catalog confirm.** Confirm the Codex plan rows (`free`, `plus`, `pro`) against the provider. Only then
      consider `entitlement.mode = "enforce"`.
- [ ] **M5 browser approval.** On a `needs-reauth` test account, run `ah credentials reauth <account> --method
codex-device`. Open the printed URL, enter the code, approve. Confirm the record returns to `healthy`
      under a new family. This is the operator's own act.
- [ ] **M6 factor storage.** Create a TOTP factor at the provider by hand. Pipe its seed to
      `ah credentials 2fa add-totp <account>`. Confirm `2fa list` shows it, and that `codex-totp-index` reaches
      the server.
- [ ] **M7 driver (only if an out-of-band driver exists).** Verify the driver against a real `needs-reauth`
      account. Confirm the OAuth scope string first. Skip this step otherwise.
- [ ] **Decisions, not runs.** Record where a rejected token is surfaced durably. Record the unattended-use
      decision for stored TOTP factors (section 1). Do not treat either as done because the checklist passed.

## 10. Known gaps

- Backoff state is in memory, and a restart clears it.
- A rejected token is not yet surfaced on the dashboard or as a durable notification.
- Encrypted registry accounts cannot be mirrored by the daemon.
- The seed prompt echoes on a terminal.
- The native `reauth` path for Codex is governed by `credentials.codex.reauth-policy` (default `custody-preserving`). The native `codex login` itself is the Codex CLI's own operator-approved flow.
- The plan-label rule disagrees between account-limits and the entitlement gate (issue
  `issues/2026-10-27-the-account-limits-plan-label-check-accepts-labels-the-entitlement-contract-rejects.org`).
- The Codex plan catalog is unverified.
- The OAuth scope string is operator-supplied and not pinned from the Codex source.
- No unattended path uses a stored factor, and none is decided.
