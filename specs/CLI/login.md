# AH CLI: Authentication and Platform Sessions

[← Back to CLI Overview](README.md)

---

## Planned Changes

### `ah enroll` folded into `ah login`

✓ Implemented (Login-First-Onboarding M6, 2026-11-08). Operator decision of
2026-11-04: `ah enroll` is retired and folded into `ah login`, so one command
connects a machine to a server, whether a person signs in or an operator
enrolls a host unattended. Plan:
[2026-10-22-Login-First-Onboarding-and-Vault-Sync.milestones.org](../../milestones/2026-10-22-Login-First-Onboarding-and-Vault-Sync.milestones.org).
`ah enroll` no longer exists: every form of it is an unknown-command usage
error. Every capability it had is an `ah login` form
([§ Unattended enrollment and enrollment management](#unattended-enrollment-and-enrollment-management),
[§ ah logout](#ah-logout)), and the NixOS `ah-enrollment-daemon` module runs
the unattended `ah login` for each declarative enrollment. The semantics stay
[Executor-Enrollment.md](../Executor-Enrollment.md)'s (§ 2.3, § 2.4), and
`ah login status` also reports each enrollment's dialed address, connection
attempt and identity expiry
([Fleet-Observability.md](../Fleet-Observability.md) § 4.2).

Migration from `ah enroll` (removed):

| Formerly (`ah enroll`)                                                                  | Now                                                                                                                                                |
| --------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah enroll install --bootstrap-token[-file]` (unattended, `ah executors mint-token`)    | `ah login --bootstrap-token[-file] <TOKEN>`                                                                                                        |
| `ah enroll install --api-key-file` (mints its own token; the NixOS `apiKeyFile` option) | removed: a headless host that holds a long-lived API key enrolls through the per-user daemon (Self-Hosted-Fleet.md §3.2)                           |
| `ah enroll install --remote-server <URL>`                                               | `ah login --server <NAME\|URL>`                                                                                                                    |
| `--identity-provider spiffe\|files\|vault\|exec` and its socket and certificate options | the same options on `ah login`                                                                                                                     |
| `--fleet-url`                                                                           | `ah login --fleet-url`                                                                                                                             |
| `--unless-enrolled` (idempotent re-runs; the NixOS `enrollments` option)                | `ah login --unless-enrolled`                                                                                                                       |
| promoting an automatic enrollment to an operator one                                    | `ah login --bootstrap-token[-file]` against a hub that has the automatic one promotes it                                                           |
| `ah enroll list`, `status` (with why a row is disconnected)                             | `ah login list`, `ah login status`                                                                                                                 |
| `ah enroll pause`, `resume`, `set-default`, `reload`, `share --team`                    | `ah login pause`, `resume`, `set-default`, `reload`, `share --team`                                                                                |
| `ah enroll uninstall` (wipes the identity)                                              | `ah logout --enrollment <NAME>` (removes that operator enrollment and wipes its identity; plain `ah logout` keeps removing only the automatic one) |
| `ah enroll daemon enable\|disable\|status\|restart\|set`                                | `ah login service enable\|disable\|status\|restart\|set`                                                                                           |
| `ah enroll install --name <ID>`, `--default`                                            | `ah login --enrollment <NAME>`, `ah login --default`                                                                                               |
| `ah enroll --state-dir`, `--control-socket`                                             | the same options on `ah login` (and its subcommands) and on `ah logout --enrollment`                                                               |
| `AH_EXECUTOR_BOOTSTRAP_TOKEN`                                                           | read by the unattended form of `ah login` only, when neither token option is given                                                                 |
| the `ah-enroll-admin` Unix group                                                        | unchanged: it gates the operator forms of `ah login`                                                                                               |

### `--server` becomes `--hub`

☐ Planned. `ah login --server <NAME|URL>` and `ah logout --server` become
`--hub`, as on every command
([Fleet-Observability.md](../Fleet-Observability.md) FOBS-AREQ16). This
rename was not part of folding `ah enroll` into `ah login`; until it lands,
every form above takes `--server`.

## Authentication Commands (`ah login`, `ah logout`)

The authentication command group connects a machine to a central Agent Harbor control plane, manages developer credentials, and synchronizes fleet platform sessions. Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines the command interface, terminal flows, exit codes, and flag precedence. For platform security, token vaults, and daemon sync mechanisms, see the authoritative domain specifications:

- [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md)
- [Executor-Enrollment.md](../Executor-Enrollment.md)

### ah login

```text
ah login [--server <NAME|URL>] [--device-name <NAME>] [--unlock <auto|password|os-keychain|tpm|passkey>]
         [--no-sync] [--browser | --device-code] [--api-key-file <PATH>] [--passphrase-file <PATH>] [--json]

ah login --bootstrap-token <TOKEN> | --bootstrap-token-file <PATH>
         | --identity-provider <spiffe|files|vault|exec> [...]
         [--server <NAME|URL>] [--fleet-url <URL>] [--unless-enrolled]
         [--enrollment <NAME>] [--default]
         [--identity-spiffe-socket <PATH>] [--identity-cert <PATH> --identity-key <PATH>]
         [--identity-vault-addr <URL> --identity-vault-role <ROLE> --identity-vault-token <TOKEN>
          [--identity-vault-mount <PATH>]]
         [--identity-exec-command <CMD>]
         [--state-dir <PATH>] [--control-socket <PATH>]

ah login --server <URL> --bootstrap-token <TOKEN> | --bootstrap-token-file <PATH>
         [--device-name <NAME>] [--json]
         (a hub bootstrap token: `bootstrap_v1_...`; see "Claiming a new hub")

ah login [--state-dir <PATH>] [--control-socket <PATH>] <SUBCOMMAND>

DESCRIPTION
  Connect this machine to a central Agent Harbor control plane — by default the
  hosted platform at `https://agent-harbor.com`, or any self-hosted `ah server` via
  `--server`. Authenticates to the platform, stores a local platform session, and
  prepares vault unlock/sync plumbing. For the hosted platform the CLI auto-selects
  its OAuth acquisition mode — local-browser Authorization-Code + PKCE when a usable
  browser and a TTY are present, the device-authorization grant otherwise — which
  `--browser`/`--device-code` force. For an OSS single-user (`api_key`) server it
  exchanges the API key for a session instead (see "OSS single-user servers" below).
  The adaptive default is stated normatively in
  [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md).

  The second form enrolls this host for the hub unattended, as an operator
  enrollment, and signs nobody in; the third manages this machine's
  enrollments (see "Unattended enrollment and enrollment management" below).

OPTIONS (signing in)
  --server <NAME|URL>          Target platform server URL or alias (default: configured remote-server or hosted platform)
  --device-name <NAME>         Human-readable name for this device in the fleet
  --unlock <METHOD>            Vault unlock method (auto|password|os-keychain|tpm|passkey)
  --no-sync                    Stop after authentication without enrolling local vault
  --browser                    Force browser-based Authorization Code + PKCE flow
  --device-code                Force OAuth2 device authorization code flow
  --api-key-file <PATH>        Log in to an OSS single-user server by exchanging the API key in this file
  --passphrase-file <PATH>     Read vault unlock passphrase from file
  --json                       Emit machine-readable JSON session metadata

OPTIONS (unattended enrollment)
  --server <NAME|URL>          The hub: the origin the bootstrap token is redeemed against
  --bootstrap-token <TOKEN>    Single-use bootstrap token (`ah executors mint-token`, or the hosted
                               executor setup UI); else AH_EXECUTOR_BOOTSTRAP_TOKEN
  --bootstrap-token-file <PATH>
                               Read the bootstrap token from this file (not with --bootstrap-token)
  --fleet-url <URL>            The QUIC gateway dialed with the redeemed SVID
  --unless-enrolled            Leave an enrollment of this name that already holds an SVID untouched
  --enrollment <NAME>          Name of the operator enrollment (default: the hub's host)
  --default                    Mark the enrollment as the default for local sessions
  --identity-provider <KIND>   Where the identity comes from: spiffe (default), files, vault or exec
  --identity-spiffe-socket <PATH>
                               SPIFFE Workload API socket (spiffe)
  --identity-cert <PATH>       Certificate chain (files)
  --identity-key <PATH>        Private key (files)
  --identity-vault-addr <URL>  Vault server URL (vault)
  --identity-vault-mount <PATH>
                               Vault PKI mount (vault; default: pki)
  --identity-vault-role <ROLE> Vault PKI role passed to pki/issue/<ROLE> (vault)
  --identity-vault-token <TOKEN>
                               Vault auth token (vault)
  --identity-exec-command <CMD>
                               Command that prints the PEM certificate chain, key and CA roots (exec)

OPTIONS (unattended enrollment and subcommands)
  --state-dir <PATH>           Override the enrollment state directory (registry and identities)
  --control-socket <PATH>      Override the enrollment-agent's control socket

SUBCOMMANDS
  list                         One row per enrollment: state, source, server
  status [<NAME>] [--json]     Each enrollment's connection (see below)
  status --server <NAME> [--json]
                               This host's user login on an OSS hub, and the daemon's connection to it
  approve <USER_CODE> --server <NAME> [--deny] [--yes]
                               Approve (or deny) a host's login request as the user
  sessions --server <NAME> [--json]
                               The user's logins on the hub, one per host
  sessions revoke <ID> --server <NAME>
                               Revoke one of them
  pause <NAME>                 Keep the enrollment's configuration, disconnect
  resume <NAME>                Resume a paused enrollment
  set-default <NAME>           Mark which enrollment local sessions use by default
  reload                       Make the enrollment-agent re-read the registry now
  share --team <ID> [--name <NAME>] [--executor <ID>]
                               Widen an owner-scoped automatic enrollment to a team
  service enable|disable|status|restart
                               The enrollment service unit (systemd/launchd/SCM)
  service set --idle-shutdown <SPEC>
                               Persist an enrollment-service setting
                               (`<N>ms`, `<N>s`, `<N>m` or `never`)
```

#### OSS hubs: logging the host in as the user

[Hub-User-Login.md](../Hub-User-Login.md) HUL-AREQ3 to HUL-AREQ5. On an OSS
hub a host's own key is a **device** key: it enrolls the host and asks for a
login, and every other call runs as the user with a login the user granted
to the host. The catalog entry names the device key:

```toml
[servers.macbook-2012]
url = "http://macbook-2012.local:39030"
auth_mode = "login"
device_key_file = "~/.config/agent-harbor/keys/macbook-2012.apikey"
```

(`device_key_file` and `api_key_file` are one key; an entry names it once.)

```text
ah login --server <NAME> [--device-name <NAME>] [--json]
ah login approve <USER_CODE> --server <NAME> [--deny] [--yes] [--json]
ah login sessions --server <NAME> [--json]
ah login sessions revoke <ID> --server <NAME> [--json]
ah login status --server <NAME> [--json]
ah logout --server <NAME>
```

**`ah login --server <name>`** against an `auth_mode = "login"` entry:

1. When the session store holds a login for the hub, it is checked with the
   hub (`GET /api/v1/auth/sessions`, renewed if needed). If the hub accepts
   it, nothing else happens: `Already logged in to <name> as <user> (login
<id>); nothing to do.`, exit 0 (`--json`: `"status": "already_logged_in"`).
2. Otherwise the device key is exchanged for a device session
   (`POST /api/v1/auth/api-key/session`), stored as the host's `oss_api_key`
   session (what enrolment uses), and the device-authorization grant runs with
   it: `POST /api/v1/auth/device/code` with `{"deviceName": <--device-name,
default the hostname>}`. The command prints the verification address and the
   user code, never a token, and polls `POST /api/v1/auth/device/token` at the
   hub's `interval` (5 s more on each `slow_down`) until it is approved, denied
   (`access_denied`) or `expires_in` runs out (`expired_token`).
3. The granted login is stored as kind `user` (with its login id and user id)
   beside the device session, and the daemon is poked to use it.

`--device-code` asks for the user login through an `auth_mode = "api_key"`
entry too. Such an entry is read as a login entry whose `api_key_file` is the
device key, and every command that reads it warns once per entry:

```text
warning: server '<name>': auth_mode = "api_key" is deprecated and read as auth_mode = "login" with its api_key_file as the device_key_file (Hub-User-Login.md HUL-AREQ5); …
```

Without `--device-code`, `ah login` on an `api_key` entry still exchanges the
key for the device session (below), so an unattended script keeps working
while the hub accepts device credentials.

**`ah login approve <user-code> --server <name>`** runs where the user
already is the user (the owner's key, a per-user key, or a user login). It
fetches the request (`GET /api/v1/auth/device/grants/{user_code}`) and shows
the requesting device's name, its enrolment identity (the device key's name),
the address it asked from and when the code expires, then asks
`Approve this login request if the device above is the one in front of you
[y/N]`. `--yes` skips the question and is required when stdin is not a
terminal. `--deny` denies instead. A request that is no longer pending is
refused before the hub is asked.

**`ah login sessions --server <name>`** lists the user's logins on the hub
(`id`, `device_name`, `key_name`, `remote_addr`, `created_at`,
`last_refreshed_at`, `expires_at`, `revoked_at`, `active`, `current`; `--json`
prints `{"sessions": [...]}`). `ah login sessions revoke <id>` revokes one
(`DELETE /api/v1/auth/sessions/{id}`); revoking this host's own login also
marks it ended locally.

**`ah login status --server <name>`** reports this host's login on the hub and
the daemon's connection to it. Exit 0 whatever the state. `--json`:

```json
{
  "server": "hub",
  "url": "http://hub.local:39030",
  "user_login": {
    "state": "active",
    "verified": true,
    "login_id": "4f6c…",
    "user_id": "single-user",
    "device_name": "macbook-2012",
    "granted_at": "2026-11-19T10:00:00+00:00",
    "access_token_expires_at": "2026-11-19T11:00:00+00:00"
  },
  "connection": { "daemon": "running", "state": "online", "last_error": null }
}
```

`user_login.state` is `active` (checked with the hub; `verified: false` and
`error` when the hub could not be asked), `ended` (with `reason`:
`login_revoked`, `login_expired` or `invalid_grant`, and `ended_at`), or
`none` (`{"state": "none"}`). `connection` is `{"daemon": "not_running"}`
when no daemon runs; its `state` is the row of `ah servers status`
(`connecting`, `online`, `offline`, `login_required`). Without `--json`:
`<name> (<url>): user login active as <user> (login <id>)`, then
`daemon connection: <state>`.

**Using the login.** Every REST-backed command and the daemon present the
user login when one is stored, renew it before it expires and on `401`, and
write the rotated pair to the store atomically. When the hub ends it
(revoked, expired), the command fails with
`user login for <name> ended: run ah login --server <name>` and **exit code
3**, and the daemon marks the server `login_required` in `ah servers status`,
logs it once and sends it nothing until the session store changes or `ah
login` pokes it. **`ah logout --server <name>`** revokes the login on the hub
(`POST /api/v1/auth/revoke` with its refresh token; `--json` reports
`"user_login_revoked"`) and then deletes it and the device session locally.

#### OSS single-user servers (API-key login)

The OSS edition of `ah server` (SQLite, API-key authentication) does not serve
the hosted platform's browser/device OAuth endpoints. When `--server` resolves to
a `[servers.<name>]` catalog entry whose `auth_mode = "api_key"` (with an
`api_key_file`, preferred, or an inline `api_key`), `ah login` exchanges that key
for a platform-shaped session at `POST /api/v1/auth/api-key/session` rather than
running a browser or device flow (Self-Hosted-Fleet.md §3.1). The access + refresh
token pair is stored in the session store exactly like an OAuth session, and the
daemon then self-enrolls this machine as usual (Executor-Enrollment.md §2.4). The
session's subject is the deployment's fixed owner id; a key the server attributes
to a specific user (its per-user key table) yields that user's session instead, so
the exchange never grants more than the key itself could. **The API key itself is
never written to the session store.** A wrong or missing key fails the login with
a clear `401`, and the server offers the exchange only when it runs single-user
with a session signing key (JWT secret) configured.

Without a catalog entry, `ah login --server <URL> --api-key-file <PATH>` logs in by
URL and offers to save the server with `ah servers add`. Refreshing a stored OSS
session uses `POST /api/v1/auth/token` with `grant_type=refresh_token`.

**Using the stored session.** Every REST-backed command addressed with
`--server <NAME|URL>` (`ah agent start`, the `ah session` commands, `ah session
attach`, `ah executors mint-token`, `ah servers proxy`) resolves the server exactly as `ah login`
does and presents the session stored for it, else the catalog entry's API key
(Self-Hosted-Fleet.md §3.5). The session store records how each session was
obtained (`kind`: `oss_api_key`, `platform` or `user`), and that decides how it is
renewed: an access token past its expiry is renewed before the command's first
request, and one the server refuses with `401` is renewed and the request
retried once — an OSS session through the `refresh_token` grant, a platform
session through `POST /api/v1/auth/refresh`. The new pair replaces the old one
atomically, so a session command keeps working past the one-hour access token
without re-running `ah login`. When the server refuses the refresh (the
refresh token expired, or its API key was removed or replaced on the server),
the command fails with a message that says to run
`ah login --server <NAME|URL>`.

**What logging in gets you:**

- **Automatic Fleet Enrollment:** The per-user server daemon notices the new platform session and enrolls the host as an owner-scoped executor for as long as it runs (see [Executor-Enrollment.md §2.4](../Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)). `ah login` signals the running server daemon so this takes effect immediately, or spawns one if none is running.
- **Fleet-Wide WebUI Control:** Every signed-in machine appears in the dashboard; tasks started from the WebUI can run on whichever machine can fulfill them.
- **Remote Attach from Any Terminal:** `ah session attach` works seamlessly across machines once mediated by an Agent Harbor server.
- **Fleet-Wide Tray Indicator:** The menu-bar/tray status switches from local sessions to "agents running anywhere in my fleet".
- **Credential Synchronization:** Vault secrets and organization credentials sync according to policy.

`--no-sync` stops after authentication (no vault enrollment). It does **not** disable fleet enrollment; use `ah login pause <name>` for that, or stay signed out. If the tenant's policy does not grant `executor.self_enroll`, login succeeds and reports that this machine cannot join the fleet.

Signing in is optional. Every Agent Harbor feature that does not inherently require a remote machine works fully signed out.

#### Claiming a new hub

A freshly booted self-hosted hub (a cloud appliance,
[One-Click-Cloud-Launchers.md](../One-Click-Cloud-Launchers.md)) has no
credential. Its operator reads the one-time bootstrap token on the hub
(`ssh <host> sudo ah server bootstrap-token`,
[server.md](server.md#ah-server-bootstrap-token)) and claims the hub from a
workstation:

```text
ah login --server https://ah.example.com --bootstrap-token bootstrap_v1_...
```

`--bootstrap-token` and `--bootstrap-token-file` carry two kinds of token, told
apart by their prefix. A token that starts with `bootstrap_v1_` is a **hub
bootstrap token** and selects this form. Any other value is an executor
enrollment token (`ah executors mint-token`) and selects the unattended form
below, exactly as before, so neither meaning changes for existing users. The
hub form takes `--server`, `--device-name` and `--json`; it refuses
`--identity-*`, `--fleet-url`, `--unless-enrolled`, `--enrollment`, `--default`,
`--api-key-file`, `--browser` and `--device-code`, which belong to other forms.
`AH_EXECUTOR_BOOTSTRAP_TOKEN` is not read by this form.

`--server` must be the hub's raw `https://` URL (there is no catalog entry
yet). Plain `http://` is accepted only to a loopback host (an SSH tunnel), so
the token that mints the owner's key never crosses a network in clear text. A
token that carries a `_fp_<sha256>` TLS pin (a hub using its internal CA,
One-Click-Cloud-Launchers.md § "Mode 2") is redeemed over a connection that is
verified against that pin and nothing else, so no certificate vouched for only
by the system's roots receives the token. The chain the server presents must
contain a certificate whose SHA-256 SPKI fingerprint is the pinned value, and
the server's certificate must validate against it for the host or IP address
given in `--server` (name or `iPAddress` SAN, validity, signature). Otherwise
the handshake fails before any HTTP request, the command exits non-zero with a
message naming the pin, the token stays unconsumed and nothing is written on
the workstation. A malformed pin is refused the same way. Over the loopback
`http://` form there is no handshake and so nothing to pin.

The command, in order:

1. redeems the token at `POST {server}/api/v1/auth/bootstrap-token/redeem`,
   sending the token and this machine's device name. The hub answers with the
   owner's durable API key, a first session and its fleet gateway address;
2. stores the API key in `<config dir>/keys/<name>.apikey` (`0600`, directory
   `0700`), first, because from then on the key exists nowhere else;
3. writes `[servers.<name>]` (`auth_mode = "api_key"`, `api_key_file` naming that
   file) to the user configuration. `<name>` is the hub's host, with `-<port>`
   appended for a non-default port. For a pinned token the verified root CA
   certificate is stored first in `<config dir>/certs/<name>.crt` (`0600`,
   directory `0700`) and the entry also carries `ca_cert_file` naming it, which
   every later `ah` and daemon REST connection to that server trusts in
   addition to the system roots;
4. stores the session in the session store, like an API-key login, and never
   stores the API key there;
5. signals the per-user daemon to reconcile the fleet, which self-enrolls this
   workstation as the hub's first executor (Executor-Enrollment.md §2.4).

Every failure after step 1 names the key file and the command that finishes the
job by hand, so the owner is never locked out of a hub they have just claimed.
The failures of step 1 print fixed messages (the hub's prose is not echoed): a
wrong token is `401`, a token already redeemed is `410` and tells the operator
to sign in with the owner's key, a hub with no pending token is `404`. A wrong
token consumes nothing. Later logins use the saved entry:
`ah login --server <name>`.

#### Unattended enrollment and enrollment management

The synopsis and options of both forms are in [§ ah login](#ah-login) above.

The **unattended form** writes an operator enrollment for the hub
([Executor-Enrollment.md](../Executor-Enrollment.md) §2.3) and signs nobody
in: it reads and writes no session, runs no browser or device grant, and
needs no terminal. Any of `--bootstrap-token`, `--bootstrap-token-file`, the
`--identity-*` options, `--fleet-url`, `--unless-enrolled`, `--enrollment` or
`--default` selects it. It refuses the sign-in options (`--api-key-file`,
`--browser`, `--device-code`, `--no-sync`, `--passphrase-file`,
`--device-name`, `--unlock`, `--json`), and `--enrollment` or `--default`
without a way to obtain the identity (a token option or one of the other
selecting options) is an error rather than a sign-in.

The options of the unattended form (formerly `ah enroll install`) mean:

- `--server` is the hub, resolved as for a sign-in (a catalog name or a raw
  URL). It is the HTTPS origin the token is redeemed against.
- `--bootstrap-token <TOKEN>` stages a short-lived, single-use enrollment
  capability, minted by `ah executors mint-token`
  ([server.md § ah executors mint-token](server.md#ah-executors-mint-token))
  or copied out of the hosted executor-setup UI. It is written mode 0600 and
  redeemed by the enrollment-agent at
  `POST {server}/api/v1/executors/enroll`; the enrollment-agent mints no token
  of its own (contrast automatic self-enrollment,
  [Executor-Enrollment.md](../Executor-Enrollment.md) §2.4.2).
  `AH_EXECUTOR_BOOTSTRAP_TOKEN` supplies the token when neither token option
  is given, and only in this form, so an ambient token never turns a person's
  `ah login` into an operator enrollment.
- `--bootstrap-token-file <PATH>` reads the token from a file (surrounding
  whitespace trimmed), so it never appears in a process listing; it is
  mutually exclusive with `--bootstrap-token`.
- `--fleet-url <URL>` is the dedicated QUIC gateway dialed with the redeemed
  SVID (the `fleet_url` the mint returns; for hosted Agent Harbor,
  `https://exec.agent-harbor.com:443`). It is distinct from `--server`.
- `--unless-enrolled` leaves an enrollment of that name that already holds an
  SVID untouched, without reading the token. Declarative setups
  run the same command at every boot with it: the first run enrolls, later
  runs keep the live identity instead of replacing it with a spent token. The
  NixOS enrollment-daemon module's `enrollments` option does exactly this
  (Self-Hosted-Fleet.md §3.2).
- A token, inline or from a file, requires the `spiffe` identity provider
  (the default). The other providers (`files`, `vault`, `exec`) bring an
  identity of their own and take no token.

`--api-key-file <PATH>` is only the OSS sign-in of
[§ OSS single-user servers](#oss-single-user-servers-api-key-login); the
unattended form refuses it. A headless host that holds a long-lived API key
enrolls through the per-user daemon (Self-Hosted-Fleet.md §3.2.1), not through
an operator enrollment; on Nix it is declared with
`services.agent-harbor.user-daemon.accounts.<account>.servers` (NixOS) or
`programs.agent-harbor.servers` (Home Manager).

The unattended form is idempotent, keyed by the enrollment name: running it
again with different options rewrites that enrollment, and the
enrollment-agent reconnects it. It writes the enrollment registry
(`$STATE/agent-harbor/enrollment-daemon/enrollments.toml`) atomically, by
temp-write and rename, and then signals the enrollment-agent's control socket
to reload; when no enrollment-agent is running the command still succeeds, and
the enrollment-agent picks the row up when it starts (`ah login service
enable`). [Executor-Enrollment.md](../Executor-Enrollment.md) §2.3 has the
full semantics and the control-socket protocol.

The enrollment is named `--enrollment`, else the hub's host. That is also the
name of the automatic enrollment signing in to that hub makes, so the
unattended form against a hub this machine is signed in to **promotes** the
automatic enrollment to an operator one in place
([Executor-Enrollment.md](../Executor-Enrollment.md) §2.4.4), keeping its
SVID. When the automatic enrollment already holds an SVID, a bootstrap token
given with the promotion is not used, and the command says so: staging it
would replace the executor identity the SVID was issued to. The daemon that
ran the automatic enrollment is told to let it go (it is never started for
this), and the enrollment-agent takes it over.

Signing in and enrolling unattended are two forms of one command, not one form
with two halves: a subcommand takes no sign-in or unattended option before it.

**`ah login status`** prints one line per enrollment, or with `--json` an
array with one object per enrollment. Each enrollment is answered by the
daemon that runs it: an operator enrollment by `ah server enrollment-agent`
(its control socket), an automatic one by the per-user daemon
(`GetFleetEnrollments` on its control socket;
[Fleet-Observability.md](../Fleet-Observability.md) §4.2). Neither daemon is
started for this. An object carries the daemon's fields — `name`,
`remote_server`, `state` (`active` or `paused`), `source` (`auto` or
`operator`), `is_default`, `spawned_secs`, `last_error`, `remint_attempts`,
`remints_succeeded` — and:

- `connection`: `connecting`, `connected` (the QUIC connection is up),
  `degraded` (it ended and the loop is reconnecting), `lost` (the last
  attempt failed and the loop is backing off) or `paused`;
- `dialed_address`: the endpoint the loop dials, the enrollment's fleet URL
  else its server, without userinfo, query or fragment;
- `connecting_since`: RFC 3339 time the current connecting episode began,
  absent while connected;
- `attempt`: the number of the connection attempt in progress, or last made,
  in the current episode (1 for the first);
- `not_after` and `expired`: the RFC 3339 expiry of the identity certificate
  and whether it has passed, when the identity is a certificate on this host
  (the `spiffe` bootstrap path and the `files` provider; absent for `vault`
  and `exec`, which fetch theirs on every connect).

An enrollment no daemon reports is printed from the registry with the fields
the registry and the certificate on disk know (`dialed_address`, `not_after`,
`expired`, and an automatic enrollment's recorded `last_error`) and
`no_live_status`: `daemon_offline` when its daemon did not answer, or
`not_running` when its daemon answered and does not run it (an automatic
enrollment whose self-enrollment failed, for one). The text form prints the
same fields as `connection=`, `dialed=`, `connecting-since=` with `attempt=`,
`identity-not-after=` with `identity-expired=`, and `(daemon offline)` or
`(no live status; its daemon is not running it)`.

A host whose configuration declares a vault join (`[servers.<name>]
join_vault = true`, [Self-Hosted-Fleet.md §3.2.2](../Self-Hosted-Fleet.md#322-declared-vault-device-enrollment-through-the-per-user-daemon))
also gets the join's state from its status record (`vault/join-status.json`,
written by the per-user daemon, read without it). The text form adds a line
`vault join (<name>, <url>): …`: `waiting for approval`, `joined the vault
<FP> as device <id>` or `error: <reason>`, and while a request waits its
fingerprint (`XXXX:XXXX:XXXX:XXXX`) and word phrase, when it was posted and
when the server drops it, and the command to run on a trusted device,
`ah credentials device approve <FP>`. With `--json`, the object of the row
whose `remote_server` is that server carries it as `vault_join` (`state`,
`server`, `catalog_name`, `updated_at_ms`, `request` with `device_id`,
`device_name`, `fingerprint`, `fingerprint_phrase`, `posted_at_ms` and
`expires_at_ms`, `pinned_vault_fingerprint`, `device_id`,
`vault_fingerprint`, `moved_aside`, `pulled`, `last_error`, and
`approve_command` while a request waits). When no row is for that server (no
session yet, or remote tasks off), the array gets an element of its own,
`{"kind": "vault_join", "remote_server": <url>, "vault_join": {…}}`, unless a
`<NAME>` filter is given. Nothing in it is secret.

The operator forms (the unattended form, `pause`, `resume`, `set-default`,
`reload`, `service`, `ah logout --enrollment`) are gated by the
`ah-enroll-admin` Unix group, as `ah enroll` was: the registry and the
enrollment-agent's control socket are group-owned by it (§2.3.1), so a caller
outside the group can neither write the one nor reach the other.

### ah logout

```text
ah logout [--server <NAME|URL>] [--forget-device] [--wipe] [--all] [--json]
ah logout --enrollment <NAME> [--state-dir <PATH>] [--control-socket <PATH>] [--json]

DESCRIPTION
  Revoke the local platform session and lock the local vault. Tears down the automatic
  enrollment for that server and wipes its identity material, so the machine leaves
  the fleet. Operator enrollments (the unattended `ah login`) on the same host
  are untouched and stay connected.

  With --enrollment (formerly `ah enroll uninstall`), removes that operator
  enrollment from the registry and deletes its identity material under
  `$STATE/agent-harbor/enrollment-daemon/<NAME>/`, so a later enrollment of the
  same name cannot inherit a stale SVID; it then signals the enrollment-agent
  to reload, and signs nothing out. An automatic enrollment is refused with the
  `ah logout --server` that removes it: while its session lasts, the daemon
  would only enroll the machine again.

  A declared enrollment (`[servers.<name>] enroll = true`, Self-Hosted-Fleet.md
  §3.2.1) is not undone by a logout: the declaration wins. `ah logout` still
  removes the session and locks the vault, but it keeps the server's automatic
  enrollment and its identity, and the per-user daemon, poked right after,
  signs in again with the entry's API key. Instead of being silently undone,
  the logout says so, once per declared server it signed out of ("The
  declaration wins: this computer stays enrolled …"), and `--json` lists those
  servers as `declared_enrollments_kept`. To sign out for good, remove
  `enroll = true` (or the entry) from the configuration first. A server counts
  as declared when this command's configuration declares it or when the daemon
  reports it as declared.

OPTIONS
  --server <NAME|URL>          Target server to log out from (default: active server)
  --forget-device              De-enroll and unregister the device from the platform
  --wipe                       Delete local synced ciphertext objects
  --all                        Attempt best-effort remote sign-out across all servers
  --enrollment <NAME>          Remove this operator enrollment and wipe its identity
                               (not with --server, --forget-device, --wipe or --all)
  --state-dir <PATH>           Override the enrollment state directory
  --control-socket <PATH>      Override the enrollment-agent's control socket
  --json                       Emit machine-readable JSON status
```

---

[← Back to CLI Overview](README.md)
