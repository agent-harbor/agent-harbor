<!-- cspell:words Yubi YubiKey psmux webauthn arised goven -->

# Self-Hosted Fleet: every machine of one operator as an executor

Status: Draft (2026-10-13). Milestones:
[2026-10-13-Self-Hosted-Fleet.milestones.org](../milestones/2026-10-13-Self-Hosted-Fleet.milestones.org).
Threat model: [Credential-Threat-Model.md](Credential-Threat-Model.md).

## 1. Goal

One person runs the **OSS edition** of the Agent Harbor server (single-user:
SQLite, or, when the operator selects it, the same single-owner server on PostgreSQL
([One-Click-Cloud-Launchers.md](One-Click-Cloud-Launchers.md) § Database Profile Selection);
API-key authentication) on one of their machines and owns a mixed set
of other machines — macOS, Linux and Windows workstations, headless servers.
The product must let them:

1. **enroll every machine as an executor** of that server — through `ah login`,
   which [Executor-Enrollment.md §2.4](Executor-Enrollment.md) makes the primary
   path for machines a person signs in to, and through the operator path (§2.3)
   for headless machines nobody signs in to;
2. **start, watch, steer and stop coding-agent sessions on any executor from
   any machine** with `ah` commands, with every session **observable in the
   user's terminal multiplexer**: `ah session attach` drives the session's PTY
   inside an ordinary pane of whichever multiplexer the user works in (tmux,
   Zellij, WezTerm, Kitty, iTerm2, Windows Terminal, …), so it shows everything
   the fleet is running;
3. run those sessions with the operator's **credentials synced through the
   server's blind vault relay** ([Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md)),
   the server never holding plaintext.

The workflow this replaces is the common hand-driven one: long-lived tmux
windows on each machine, reached over SSH, each running an agent CLI.

## 2. Gaps

Verified against `agents` @ `2a4b8d9a1` (2026-10-13):

1. **`ah login` cannot reach an OSS server.** Login needs the OAuth endpoints
   (`/api/v1/auth/device/*`, `/api/v1/auth/authorize`, `/api/v1/auth/token`)
   that only the platform edition serves; the OSS server accepts `ApiKey` or an
   HS256 JWT; `resolve_server` rejects catalog names ("server names are not
   wired"); the enrollment code never reads `[servers.<name>]` entries.
2. **The operator path is REST-only and under-documented.** Bootstrap tokens
   are minted with raw HTTP against `POST /api/v1/executors/bootstrap-token`;
   `ah enroll install --bootstrap-token/--fleet-url` exist in code but not in
   [CLI/server.md](CLI/server.md) or Executor-Enrollment §2.3.
3. **The OSS hub's identity is ephemeral.** With `--server-identity dev`, SVIDs
   and enrollment tokens do not survive a server restart, so every executor
   must re-enroll; there is no supported persistent CA / signing-key setup for
   OSS deployments.
4. **No placement on a SingleUser server.** `ah agent start --executor <id>`
   is honoured only in MultiTenant deployments with the platform enabled; the
   CLI sends `requires` empty; executors enrolled through the daemon may not
   advertise features.
5. **Session commands cannot authenticate to an OSS server.** The
   `session attach` WebSocket sends no `Authorization` header; session
   commands do not resolve `[servers.<name>]` catalog entries.
6. **Attach has no multiplexer placement.** `ah session attach` drives the
   session's PTY in the current terminal only; nothing opens it in a new
   multiplexer window or pane, reuses an existing one, or restores one per
   running session. (`ah session watch` places panes, but they stream logs,
   which cannot show or drive a full-screen agent TUI.)
7. **Credentials do not reach a second device.** Enrolling a device into an
   existing vault, daemon-side materialization of pulled objects, launching
   encrypted-at-rest accounts and deletion tombstones are missing (specified in
   §3.6, delivered by milestone M7).
8. **macOS ignores a `~/.config` user configuration** until the
   `user-config-location` switch ([Configuration.md](Configuration.md)) is
   implemented; configuration writes can lose concurrent edits until the
   compare-and-swap commit is implemented.

## 3. Design

### 3.1 `ah login` against an OSS server

`ah login --server <NAME|URL>` resolves a `[servers.<name>]` catalog entry.
When the server is an OSS single-user server and the entry has
`auth_mode = "api_key"` (`api_key_file` or `api_key`), login exchanges the API
key for a platform-shaped session instead of running a browser or device flow:

```
POST /api/v1/auth/api-key/session
Authorization: ApiKey <key>
{ "device_name": "<host>", "scopes": ["executor.self_enroll", "sessions", "vault"] }
→ 200 { "access_token": "<HS256 JWT>", "refresh_token": "…", "expires_in": 3600,
        "user_id": "<deployment owner id>" }
```

- The JWT is signed with the server's HS256 session key; its subject is the
  deployment's fixed owner id, so self-enroll's ownership anchoring applies
  unchanged.
- The CLI stores it in the `SessionStore` like an OAuth session and pokes the
  daemon (`ReconcileFleet`); enrollment then follows §2.4 with no special case:
  `POST /api/v1/executors/self-enroll`, a `source = "auto"` row in
  `enrollments.toml`, redeem, connect.
- Refresh uses `POST /api/v1/auth/token` with `grant_type=refresh_token`, which
  the OSS server implements for these sessions only.
- The API key is never written to the session store.
- A failed exchange prints a fixed message, not the server's prose. For
  `session_signing_unavailable` it names the server URL, the missing session
  signing key and the hub-side remedy (`--server-token-key`, `AH_JWT_SECRET`).
- Without a catalog entry, `ah login --server <URL> --api-key-file <PATH>` works
  and offers to add one.

#### Requirements

Decision of the operator, 2026-11-18, answering why a capture taken through
one host could name only that host's sessions: the hub withheld every other
host's prompt, workspace and branch from the credential the capture used.
It changes only by the operator's decision
([Spec-Driven-Development.md § Requirements vs. Design](../ah-lib/guides/Spec-Driven-Development.md#requirements-vs-design)).
The operator's words:

> I don't understand how this issue arised. I definitely expect all my fleet
> hosts to be logged in with the hub, and when you are logged it, I expect the
> credentials of the user to goven what is accessible, not the credentials of
> the device. Device credentials are only for enrolling with the hub, not for
> exercising any other API

##### SHF-REQ6: A logged-in host reaches the hub as its user; its device credential only enrolls it

☐ Not verified. On 2026-12-18 the hub key in m3's catalog read other hosts'
sessions with their titles, but that key is the hub's own API key, not a
person's login, so it does not tell whether reads follow the user or the
device.

Every host of a fleet is logged in with its hub. What a request made from a
logged-in host may read or change on the hub, through its daemon or directly,
is decided by the logged-in user's credentials and permissions, the same on
every host of that user. A host's device credential (its enrollment identity)
is used to enroll the host with the hub and for nothing else: the hub accepts
it on no other route, and it neither widens nor narrows what the user sees.

- _Rationale:_ access follows the person, not the machine they happen to be
  on.
- _Observed:_ on two hosts logged in as the same user, `ah session list` and
  `GET /api/v1/sessions` through each host's daemon list the same sessions of
  every host of the fleet, with the prompt, workspace and branch the user may
  read; a request to any hub route other than enrollment that presents only a
  device credential is refused.

### 3.2 Operator enrollment ergonomics

`ah executors mint-token --server <name> [--executor-id <id>] [--ttl <dur>]`
prints a bootstrap token (wrapping `POST /api/v1/executors/bootstrap-token`).
The unattended `ah login --server <url> --bootstrap-token <T> [--fleet-url <url>]`
is documented in [CLI/login.md](CLI/login.md#unattended-enrollment-and-enrollment-management)
and Executor-Enrollment §2.3. The NixOS
enrollment-daemon module accepts the token from a file so that headless hosts
enroll declaratively. A headless host that keeps a long-lived API key instead
enrolls through the standard per-user daemon (§3.2.1).

#### 3.2.1 Headless enrollment through the per-user daemon

Product-owner rule: the standard installation creates a single service, the
per-user daemon (`agent-harbor-daemon`, which runs
`ah server start --no-access-point-loop --at-startup`). It may start other
processes, and keeping the executor enrolled is part of its job. Nobody writes
a service of their own to stay enrolled.

A headless host has nobody to run `ah login`. Its configuration declares the
enrollment instead, and holds a long-lived, revocable API key in a file:

```toml
[daemon]
autostart = true

[servers.hub]
url = "https://hub.example"
auth_mode = "api_key"
api_key_file = "/run/secrets/agent-harbor-hub.key"
enroll = true
```

**The declaration.** `enroll = true` is valid only with
`auth_mode = "api_key"` and `api_key_file`. An inline `api_key` is refused, so
that the secret stays out of configuration files. The daemon reports an entry
that sets `enroll` and cannot be honoured in its log, and on the server's
enrollment row (`ah login status`). The report names the key at fault and
never quotes a value. Declarations are read from the system, managed and user
layers only ([Configuration.md](Configuration.md#the-managed-layer)), never
from a repository's, a workspace's or the environment's, because a
declaration names a key file and a server to send the key to.

**What every reconciliation pass does.** For each declaration, before the
§2.4 reconciliation of Executor-Enrollment.md:

1. No session for the entry's `url` in the session store: the daemon exchanges
   the key (`POST /api/v1/auth/api-key/session`, §3.1). It runs the same code
   `ah login` runs, and stores the session in the same shape (kind
   `oss_api_key`).
2. A session exists, and this pass is about to mint (no usable SVID and no
   redeemable capability staged): if the access token has expired, or the
   last attempt failed, the daemon renews the session
   (`POST /api/v1/auth/token`). When the renewal is refused (refresh token
   expired, key revoked), it exchanges the key again.
3. Otherwise nothing. A restart, or a pass that finds a usable SVID, makes no
   exchange and no mint.

The ordinary pass then keeps or creates the `source = "auto"` row and
self-enrolls (Executor-Enrollment.md §2.4.2). A revocation re-mint (§2.4.1)
runs step 2 first. A declared row is wanted whether or not a session exists,
so it is never torn down as an orphan.

The key file is read on every attempt, trimmed. An empty or unreadable file is
an error naming the file. A rotated key is therefore picked up without a
restart. The key reaches no log line, error message, session store or
enrollment registry; the session store holds only the tokens the hub minted.

**Failures.** A failed exchange (refused key, unreachable hub, a hub without a
signing key) is recorded as the row's `last_error`, which `ah login status`
shows, and in the daemon log. It never stops the daemon. A pass runs at daemon
start and on every `ReconcileFleet` poke. A daemon that started with a
declaration also runs a retry loop. While a declared enrollment is unsettled
(no session, or no usable identity), the loop runs a pass after 30 s, then
doubles the wait up to 30 minutes. When a key file changes it runs a pass at
once and starts the schedule over from 30 s. A settled enrollment costs no pass at all. The declarations are
re-read from the host configuration on each retry and each poke. A
declaration added to a running daemon applies at its next start or the next
`ah` command that pokes it.

**Lifecycle.**

- _Idle._ A declared enrollment holds the daemon up, connected or not, while
  `daemon.accept-remote-tasks` is true. The daemon is what retries it, and an
  idle exit is status 0, which the service manager does not restart
  (Auto-Daemonization.md § _Activity and idle shutdown_).
- _Run at startup._ A declaration does **not** imply `daemon.autostart`. The
  startup service's gate stays one boolean that the user and the settings
  screens own, and the two settings answer different questions. So a
  headless host's configuration sets both, and a deployment module that
  writes the declaration writes `daemon.autostart = true` beside it. If the
  key is off, the startup service exits as always. Its message then also
  names the declaration and the missing setting.
- _Accept remote tasks._ Defaults to true, so a headless host sets nothing
  else. Set to false, it withholds the machine: no sign-in for declarations,
  and no auto rows.
- _Logout._ `ah logout --server <name>` on a declared server removes the
  session and locks the vault, but the declaration wins. The row and its
  identity stay, and the daemon's next pass (the poke `ah logout` sends)
  signs in again with no mint. `ah logout` prints that this will happen
  instead of being silently undone ([CLI/login.md](CLI/login.md#ah-logout)).
  To sign out for good, the declaration goes first.

**Vault.** An executor opens accounts sealed for its device only with the
vault passphrase in the daemon's environment (§3.6.5): `AH_VAULT_PASSPHRASE`
or `AH_VAULT_PASSPHRASE_FILE` (the file's line terminator is trimmed). A
headless deployment names a file, so the passphrase is not in the unit's
environment block.

**Configuration delivery.** A deployment tool must neither own the user file
(which `ah config set` writes) nor give its settings to every account on a
multi-user host. It writes the account's **managed** file
([Configuration.md § The managed layer](Configuration.md#the-managed-layer)),
which loads above the system layer and below the user layer:

- _NixOS_ (one named account): write `/etc/agent-harbor/users/<account>.toml`
  (`environment.etc."agent-harbor/users/<account>.toml"`). Every `ah` that
  account runs reads it, its daemon and its shells alike, and no other
  account does. The shared `systemd.user.services.agent-harbor-daemon` unit
  needs no per-user setting for it.
- _Home Manager_: write the file to a stable path,
  `$XDG_CONFIG_HOME/agent-harbor/managed.toml` (beside `config.toml`, which it
  never writes), and set `AH_MANAGED_CONFIG=<that path>` both in the daemon
  unit's `Environment=` and in `home.sessionVariables`, so the daemon and
  interactive `ah` (`ah logout` included) read the same declarations. A
  stable path rather than the generated store path, because the unit is not
  restarted by a switch (`X-RestartIfChanged = false`): a store path would
  leave the running daemon and open shells naming the previous file.

The vault passphrase file reaches the daemon's environment the same way: the
Home Manager unit sets `AH_VAULT_PASSPHRASE_FILE` in its `Environment=`. The
NixOS unit is shared by every account, so it loads
`EnvironmentFile=-/etc/agent-harbor/users/%u.env`, a file that exists only for
an account declared with a passphrase file and holds only
`AH_VAULT_PASSPHRASE_FILE=<path>`. An environment file and not a
configuration key, because both readers of the passphrase, the daemon's vault
unlock and the REST server's credential stores, resolve it from the
environment, before and apart from configuration.

**When a changed declaration takes effect.** Neither module restarts a
running daemon: the user unit is `restartIfChanged = false`, so a switch never
interrupts sessions. The managed file is re-read on each retry and on every
`ah` command that pokes the daemon, so a changed or added server applies at
the next `ah` command or the next daemon start. `daemon.autostart` is read
when the startup service runs, at boot (lingering) or login. A changed
passphrase file _path_ applies when the account's daemon next starts
(`systemctl --user restart agent-harbor-daemon`, or a reboot); a rotated key
or passphrase in the same file needs no restart.

**Both modules declaring for one account.** The managed layer is one file,
not a merge of two: `AH_MANAGED_CONFIG`, when set, names it _instead of_
`/etc/agent-harbor/users/<account>.toml`
([Configuration.md § The managed layer](Configuration.md#the-managed-layer)).
So when Home Manager declares for an account that the NixOS
`accounts.<account>` also declares, Home Manager's `managed.toml` wins for
every process that carries its `AH_MANAGED_CONFIG`: its daemon unit, and the
shells that load `home.sessionVariables`. Those processes ignore the NixOS
file entirely; none of its servers or settings apply. Home Manager's unit
also takes the place of the shared one for that account
(`~/.config/systemd/user` comes before `/etc/systemd/user`), so the NixOS
account's `vaultPassphraseFile` environment file is not loaded either. Only
its `linger` still applies. A process started without the variable, such as a
shell that does not source the session variables, reads the NixOS file, so
the two can disagree. Declare an account's enrollment in one module only.

The key file and the passphrase file are the deployment's secrets: readable by
the account and by nobody else, and never in the store. Both modules assert
that each is an absolute path outside the Nix store; the passphrase file's
path must also carry no whitespace, quote or backslash, since it travels in a
unit's environment.

##### Module options

NixOS (`nixosModules.ah-user-daemon`), per account:

| Option                                                                    | Default | Writes                                                       |
| ------------------------------------------------------------------------- | ------- | ------------------------------------------------------------ |
| `services.agent-harbor.user-daemon.accounts.<account>.servers.<name>.url` | —       | `[servers.<name>] url`                                       |
| `….servers.<name>.apiKeyFile`                                             | —       | `api_key_file` (and `auth_mode = "api_key"`)                 |
| `….servers.<name>.enroll`                                                 | `true`  | `enroll`                                                     |
| `….servers.<name>.joinVault`                                              | `false` | `join_vault = true` (§3.2.2)                                 |
| `….servers.<name>.vaultFingerprint`                                       | `null`  | `vault_fingerprint` (§3.2.2)                                 |
| `….servers.<name>.deviceName`                                             | `null`  | `device_name` (§3.2.2)                                       |
| `….servers.<name>.settings`                                               | `{}`    | further keys of `[servers.<name>]`                           |
| `….accounts.<account>.autostart`                                          | `true`  | `[daemon] autostart`                                         |
| `….accounts.<account>.vaultPassphraseFile`                                | `null`  | `/etc/agent-harbor/users/<account>.env`                      |
| `….accounts.<account>.linger`                                             | `true`  | `users.users.<account>.linger`, so the daemon starts at boot |
| `….accounts.<account>.settings`                                           | `{}`    | further top-level keys of the managed file                   |

The module requires `enableService` (the default) for any account. Lingering
sets an option of `users.users.<account>`, so the account must be declared
there; for an account created outside NixOS set `linger = false` and run
`loginctl enable-linger <account>`.

```nix
{
  services.agent-harbor.user-daemon = {
    enable = true;
    accounts.alice = {
      servers.hub = {
        url = "https://hub.example";
        apiKeyFile = "/run/secrets/agent-harbor-hub.key"; # e.g. agenix/sops-nix, owned by alice
      };
      vaultPassphraseFile = "/run/secrets/agent-harbor-vault-passphrase";
    };
  };
}
```

Home Manager (`homeManagerModules.agent-harbor`, `programs.agent-harbor`):
`servers.<name>` (the same `url`, `apiKeyFile`, `enroll`, `joinVault`,
`vaultFingerprint`, `deviceName`, `settings`), `vaultPassphraseFile`,
`settings`, and `autostart`, which defaults to `true` when a server is
declared with `enroll` or `joinVault` and to `null` (the user's own setting)
otherwise. Linux only, with `enableDaemon` (the default there): on macOS the
module installs no LaunchAgent that could hand the daemon the declaration, so
it asserts instead.

```nix
{
  programs.agent-harbor = {
    enable = true;
    servers.hub = {
      url = "https://hub.example";
      apiKeyFile = "/run/secrets/agent-harbor-hub.key";
    };
    vaultPassphraseFile = "/run/secrets/agent-harbor-vault-passphrase";
  };
}
```

The operator bootstrap-token path is unchanged: a host enrolled by its
operator with a one-time token uses the enrollment-daemon module's
`enrollments` option (§3.2), not these options.

##### Under a test run

A test run's daemon reaches only servers on this host. Under a test run
(`NEXTEST` or `AH_TEST_HARNESS` set and not `0`, or a non-empty
`AH_TEST_SUITE_RUN_ID`), a declaration (or a vault join) whose `url` is not
on this host is an error on its row, not an entry: the daemon does not sign in
to it and logs why. The fleet pass likewise skips a stored session for such a
server, so it neither mints a self-enroll capability nor enrolls there. "On
this host" means every address of the URL's host is a loopback address: an
IP literal is checked as written, and a host name is resolved, so the
stand-in names a test maps to loopback keep working, while a name that does
not resolve is refused (`ah_rest_client::test_isolation::off_host_refusal`).
The same check holds for the CLI's own commands and for every request: the
CLI's server resolution (`ah login --server`, `--server <NAME|URL>` of every
REST-backed command, the configured remote server) refuses such a server
before it reads a credential, and the REST client refuses to send any request,
or open a session-event stream, to one, with `RestClientError::RefusedUnderTest`
naming the server. Every server a test uses is a stand-in on loopback; the
rule holds whatever a test's environment or configuration says. It is the second guarantee beside the
configuration loader's withholding of the host layers (Configuration.md
§"Host layers under a test run"): on 2026-12-03 test daemons signed in to the
production hub with the host's API key and asked it, hour after hour, to
enroll the host's device
(`issues/2026-12-03-test-daemons-signed-in-to-the-production-hub-through-the-hosts-managed-config-security.org`).

#### 3.2.2 Declared vault-device enrollment through the per-user daemon

##### Requirements

Decision of the product owner, 2026-11-20, on how a newly added machine
becomes a device of the operator's vault. It changes only by the product
owner's decision
([Spec-Driven-Development.md § Requirements vs. Design](../ah-lib/guides/Spec-Driven-Development.md#requirements-vs-design)).
The single-service rule of §3.2.1 stands: there is no separate unit or
service for this; the per-user daemon performs the vault-device enrollment
itself.

###### SHF-REQ5: A machine configured once joins the vault on its own; only the approval is manual

✓ Implemented. The daemon's pass is tested end to end against a real relay
(`crates/ah-cli/tests/fleet_credentials_m7.rs`, the `test_declared_vault_join_*`
tests), the move-aside in `crates/ah-vault/tests/join_and_projection.rs`, and
the module options by `just test-user-daemon-module-nix` and
`tests/nix-home-manager-module/managed-config-declares-enrollment.sh`.

The per-user daemon of a machine is configured once, declaratively, when it is
first installed. On a newly added machine it then signs in (§3.2.1) **and**
becomes a device of the vault the operator's other machines share, with no
command run on that machine and no unit or service besides the daemon. The one
manual step is the approval on a device that already holds the vault, by the
fingerprint the new machine shows (`ah credentials device approve <FP>`).

- _Rationale:_ a fleet of headless hosts is provisioned from one deployment
  definition; a step that needs a shell on each new host (`ah credentials
device enroll`) does not scale with it, while the fingerprint check is what
  keeps a relay or a stranger out of the vault and must stay human (§3.6.1).
- _Observed:_ on a host whose managed configuration declares the join and a
  passphrase file, and on which nobody runs `ah`, `ah login status` shows a
  pending fingerprint and the approve command; after
  `ah credentials device approve <FP>` on a trusted device, the host is listed
  by `ah credentials device list` and launches a vault account, with no further
  step on it.
- _Clarified 2026-11-22:_ "configured once" includes a host whose vault key
  was deployed as a symlink into a secrets mount and whose deployment then
  stopped deploying it, so the link dangles while the rest of the vault stays
  on the host. Such a host joins on its own like any other; it is never stuck
  on an error that only a shell on the host could clear (Design, "A vault
  whose key is gone").

##### Design

Serves: SHF-REQ5.

**The declaration.** A key of the server entry whose relay carries the
request, next to `enroll`:

```toml
[servers.hub]
url = "https://hub.example"
auth_mode = "api_key"
api_key_file = "/run/secrets/agent-harbor-hub.key"
enroll = true
join_vault = true
vault_fingerprint = "ABCD:EF01:2345:6789"  # optional pin
device_name = "builder"                    # optional, the host name otherwise
```

- `join_vault = true` declares the join. It is read from the system, managed
  and user layers only, never from a repository's, a workspace's or the
  environment's, for the reason §3.2.1 gives for `enroll`: it names a server to
  send a request to and, through the passphrase, decides what protects the
  vault on this host.
- At most one server entry may set it: a host joins one vault. Several are each
  reported and none is honoured.
- It needs a session for that server. An entry with `auth_mode = "api_key"`
  authenticates with its `api_key_file` (read on every attempt, like the
  declared enrollment's; an inline `api_key` is refused). Any other entry uses
  the session stored for its `url` (an `ah login`, or the exchange of a
  declared enrollment of the same server), renewed first when its access token
  has expired. A declaration with neither is a recorded error naming the
  server.
- `vault_fingerprint` pins the vault: at least 16 hex digits, as
  `ah credentials device list` shows `vault` on a trusted device. A grant from
  another vault is then refused before anything is written, as with
  `--vault-fingerprint` (§3.6.1). `device_name` is the name the request is
  posted with: non-empty, at most 64 characters, no control characters. Either
  key without `join_vault = true`, a non-boolean `join_vault`, and a pin that is
  not a fingerprint are refused by name; the message never quotes a value.
- The passphrase this device protects its own copy of the vault with is the
  daemon's vault passphrase (§3.2.1 "Vault"): `AH_VAULT_PASSPHRASE`, or the file
  `AH_VAULT_PASSPHRASE_FILE` names (`vaultPassphraseFile` in the modules). A
  declaration whose daemon has no usable passphrase is a recorded error that
  names the variables or the file and the kind of failure (missing, unreadable,
  empty), never its contents. No passphrase, key or token reaches a log line,
  an error or the status record.
- `daemon.accept-remote-tasks` does not govern it: it withholds the machine's
  capacity, not its access to the operator's credentials.

**What a pass does.** The daemon runs the join's pass at its start and on
every `ReconcileFleet` poke (after the sign-in of §3.2.1, on a task of its own,
so a poke's reply does not wait on the relay), and on its retry loop by the
schedule below. Passes never overlap. A pass calls the same functions
`ah credentials device enroll` calls, without prompts and without waiting:

1. A host whose vault is **this device's own** does nothing at all: no request,
   no relay call, no write. "Own" means its `umk.json` opens under the
   passphrase, its `this-device.json` keypair opens under the same Root Unlock
   Key, and its roster lists that device with those keys. Once a pass finds
   that, no further pass runs while the vault's membership files (below) are
   unchanged.
2. A vault key file that exists but cannot be read (an unreadable or
   malformed regular file, a link whose target exists but cannot be read, a
   link loop) is a recorded error that changes nothing; the next pass tries
   again. A key file that is a **dangling symlink** (the entry is a link and
   following it finds nothing) is not such an error: it is a held vault whose
   key is gone, and the pass goes on to rule 3 (below, "A vault whose key is
   gone").
3. Otherwise the pass posts the request, or resumes the one saved in
   `vault/pending-enrollment.json` (§3.6.1): the same passphrase and the same
   server are required, a resumed request is never posted again, and it keeps
   the name and the pin it was posted with.
4. It asks the relay once. **Pending:** it records the fingerprint and returns.
   **Gone** (the relay keeps a request for one hour, and its owner can remove
   it): it deletes the saved request, posts a new one in the same pass and
   records the new fingerprint. **Approved:** it verifies the grant against
   every pin, joins (below), and pulls and materializes the vault's accounts
   exactly as the background pass of §3.6.2 does. A pull that fails is recorded
   and retried by the next passes until it completes; the join stands.
5. A relay that cannot be reached, a refused key and any other failure keep the
   saved request, are recorded and logged, and never stop the daemon.

**When a request is checked.** While a request waits, a pass runs every 30 s
(on the retry loop's 15 s tick, so an approval is noticed within 45 s), apart
from the enrollment's backoff. After a failed pass the next one waits 30 s,
doubling up to 30 minutes; a successful pass starts that over. A declared join
holds the daemon up (no idle exit) until a pass finds this host a device.

**A vault on the host that is not this device's own.** A host may hold a vault
it is not a device of: a deployed copy of `umk.json` (possibly a symlink into a
secrets mount), or a whole vault directory whose `this-device.json` the
configured passphrase does not open as this device's (rule 1). The join
treats it so:

- **It is pinned.** The vault fingerprint is read from that `umk.json` (its
  identity public keys), and the request is saved pinned to it, so the pin
  survives the move below and a restart. A grant from any other vault is
  refused: the request is removed from the relay and the host, nothing is
  moved or written, and the error says which vault the host holds. A declared
  `vault_fingerprint` that names another vault than the one held is refused
  before anything is posted.
- **It stays in place until the grant arrives and verifies.** Moving it aside
  when the request is posted would take a working credential store from the
  host (the REST server's credential stores and a proxy's custody read the
  shared copy) for a request that may never be approved, may expire, or may be
  answered by another vault. So nothing of the host's vault changes before
  the join: the pending request lives beside it in
  `vault/pending-enrollment.json` (also beside a foreign `this-device.json`,
  which an interactive enrollment's save would refuse).
- **A symlinked `vault/` directory is refused.** When the vault directory
  itself is a link (a whole vault deployed as one link into a shared mount),
  every rename and write of the join would happen in the link's target. The
  pass records an error naming the directory and posts nothing; deploy
  `umk.json` alone, or replace the link with a directory.
- **Then it is moved aside, not deleted.** Once the grant has been verified end
  to end (the inviter signature, that it names this device, that the identity
  keys open under its UMK, that it is for the held vault), the files of this
  host's **membership** of a vault are renamed, together, into a new directory
  `vault/displaced/<UTC stamp>[-n]/` of the same vault directory: `umk.json`,
  `this-device.json`, `devices.json`, `unlock.json` and `recovery.json`, each
  that exists. Each is written for one device by one device, so a copy of
  another host's is not this host's. A rename within one directory is one
  atomic step on one filesystem; a symlink is renamed as the link, so its
  target in the secrets mount is untouched and nothing is ever written through
  it. A rename that fails (a file that is itself a mount point) undoes the
  ones made, and the join fails with nothing changed. Then this device's own
  `umk.json`, `this-device.json` and `devices.json` are written; a write that
  fails puts the moved files back.
- **The vault's contents stay.** `objects/`, `sync-state.toml` and `teams/` are
  sealed under the vault's UMK and the join is pinned to the same vault, so
  they remain valid for the new device and are kept, as the copied-vault join
  of `device enroll` always kept them (decision Q49). Files that are not the
  vault at all are not touched: the platform session store (`session.json`),
  the unlock marker and the join's status record.
- **A vault whose key is gone.** `umk.json` is a dangling symlink, exactly:
  `lstat` finds a link and `stat` fails with "not found" (any other failure
  is rule 2's error). This is what a secrets manager leaves when it stops
  deploying a linked vault key: `this-device.json`, `devices.json`, `objects/`
  and `sync-state.toml` stay. Nothing opens without the key, so there is no
  device vault to protect from a mistyped passphrase; the host joins like a
  holder of a copy, under both the daemon and `ah credentials device enroll`,
  and at the join the dangling link is moved aside with the other membership
  files, renamed as the link, never followed (its missing target is never
  created). The request changes nothing on the host before the approval, so
  a link that dangles only because its mount is late costs at most a request
  the operator does not approve; once the target appears the next pass reads
  the fingerprint and pins a saved request to it as usual.
  - _Pinning._ The vault fingerprint is a hash of the identity public keys,
    which only `umk.json` records: `this-device.json` holds this device's own
    keys, `sync-state.toml` and `objects/` hold versions and ciphertext. The
    roster (`devices.json`) holds, for every device the vault invited, the
    identity's Ed25519 signature over that device's keys. An Ed25519 public
    key cannot be recovered from a signature, so no fingerprint is derived
    from it; but the grant carries the identity's public key, and checking
    that key against those signatures needs neither the UMK nor any unlocking.
    The request is therefore saved pinned to the roster's invited devices
    (`expect_vault_signed_devices` in `pending-enrollment.json`, kept like the
    fingerprint pin so it survives the move and a restart), and a grant whose
    identity did not sign **every** one of them is refused exactly as a grant
    of another vault is: removed from the relay and the host, nothing moved or
    written. Only a holder of the identity's private key can make those
    signatures (and the identity keys never change; a UMK rotation re-wraps
    them), so this pin defends against a relay that answers with a vault of
    its own making as the fingerprint pin does. It trusts the roster on the
    host exactly as far as the fingerprint pin trusts `umk.json`: both were
    put there by the same deployment, and whoever can rewrite one can rewrite
    the other.
  - _When nothing pins it._ A roster that lists only a self-enrolled first
    device (which no identity signed), or no roster, pins nothing: the request
    is **not** pinned to a vault, as on an empty host, unless `vault_fingerprint`
    is declared. The status record (`unpinned`), `ah login status` and the
    daemon log (a warning, once per request) say so plainly, and once joined
    the status line asks the operator to compare the joined vault's fingerprint
    with `ah credentials device list` on a trusted device. A roster that exists
    but cannot be read or parsed is rule 2's error, not "no pin": joining
    unpinned over it would silently weaken the check. The vault's contents
    (`objects/`, `sync-state.toml`, `teams/`) stay, as for every held vault;
    they are kept on the assumption that the approving device is of the same
    vault, which only the operator's fingerprint comparison confirms here.
    Should it be another vault, they are the held vault's and do not open
    under the joined one.
  - `ah login status` shows the dangling link's path and the pin
    (`held_key_dangling`, `pinned_to_held_roster` in the record).
  - A host that was the vault's own device before its key went missing
    joins as a new device; its earlier device record stays on the vault's
    roster until it is revoked from a trusted device.
- **A deployment stops deploying the copy.** A deployment that puts the copy
  back after the join (a secrets manager that re-creates the link at boot)
  makes the host a holder again; the next pass finds a vault that is not its
  own and asks to join again, which needs another approval. Declaring the join
  replaces deploying `umk.json`.

`ah credentials device enroll` uses the same join, so a copy-holding host
enrolled by hand also keeps its copy under `vault/displaced/`. It still refuses
a host that is a device (it never treats a device vault as foreign), but a
host whose key file is a dangling symlink is not one: it enrolls, says that
the key link dangles and whether the join is pinned, and, when it was not,
prints the joined vault's fingerprint to compare. Both
check the host again when the grant arrives, before anything moves: a vault
that became this device's own in the meantime (the other of the two finished
first) is never moved aside.

**What the operator sees.** `vault/join-status.json` (owner-only) records
after every pass that did something: the state (`pending`, `joined`,
`error`), the request's device id, name, fingerprint (`XXXX:XXXX:XXXX:XXXX`)
and word phrase, when it was posted and when the relay drops it (posted plus
one hour, by this host's clock), the vault pin, the joined device and vault,
where a held vault was moved, whether the first pull completed, and the last
error. `ah login status` reads it without the daemon
([CLI/login.md](CLI/login.md#ah-login)): a `vault join` line with the
fingerprint, the phrase and `ah credentials device approve <FP>` to run on a
trusted device; with `--json`, a `vault_join` object on the row of that server,
or an element of its own (`"kind": "vault_join"`) when no row is for it. The
daemon logs the fingerprint, the phrase and the command once per request (at
the first pass that sees it after a start, and for each new request), and
every failure.

**On every OS.** The pass is OS-independent: the daemon reads the declaration
from the managed layer on Linux, macOS and Windows alike
([Configuration.md § The managed layer](Configuration.md#the-managed-layer)),
and the passphrase from its environment. The modules that write it are the
NixOS module and, on Linux only, the Home Manager module (the same limit as
§3.2.1's declarations); on macOS and Windows the managed file and the
passphrase variable are provided by whatever deploys the host.

**Background sync.** The join pulls once. The periodic sync of §3.6.2 starts
with the daemon when a vault and a session for the daemon's configured server
exist, so on a host joined by a running daemon it starts at the daemon's next
start; until then the declared join's pull is the host's copy of the vault.

##### Module options

The join is declared per server, next to `enroll` (§3.2.1 "Module options"):
`joinVault` (default `false`) writes `join_vault = true`, `vaultFingerprint`
writes `vault_fingerprint`, and `deviceName` writes `device_name`. Both modules
assert that at most one server sets `joinVault`, that an account or user with
one sets `vaultPassphraseFile`, and that `vaultFingerprint` and `deviceName`
are set only beside `joinVault`. Home Manager's `autostart` defaults to `true`
when a server sets `joinVault`, since the daemon is what joins.

```nix
{
  services.agent-harbor.user-daemon = {
    enable = true;
    accounts.alice = {
      servers.hub = {
        url = "https://hub.example";
        apiKeyFile = "/run/secrets/agent-harbor-hub.key";
        joinVault = true;
        vaultFingerprint = "ABCD:EF01:2345:6789"; # `vault` of `ah credentials device list`
      };
      vaultPassphraseFile = "/run/secrets/agent-harbor-vault-passphrase";
    };
  };
}
```

### 3.3 Durable OSS hub identity

The OSS server accepts a persistent SVID CA and token-signing key (paths in
configuration, generated on first start when absent and kept across restarts),
so enrollments survive restarts and upgrades. The NixOS fleet-hub module
exposes them as options together with `byo-executors`, the executor gateway URL
and listener binding, and an API key read from a file.

- `ah server start --server-ca-cert <P> --server-ca-key <P>` (any identity
  mode) loads the CA, generating it on first start (`0600`); an existing
  operator-provisioned pair from the earlier `files` setup is used unchanged, so
  such a deployment keeps its enrollments across the upgrade. A certificate
  without its key is refused rather than replaced.
- `--server-token-key <P>` holds the token-signing key. Bootstrap tokens are
  signed with a key derived from it; on an API-key server without
  `AH_JWT_SECRET`, so are the sessions of the §3.1 exchange.
- **Default token-signing key.** When API-key authentication is configured
  (`AH_API_KEY`, `AH_API_KEY_FILE` or `AH_API_KEYS_DIR`), `AH_JWT_SECRET` is
  unset and no `--server-token-key` is given, the hub uses the token-signing
  key at `token-signing.key` under the agent-harbor state directory (the
  directory of [State-Persistence.md](State-Persistence.md): `$AH_HOME` when
  set, otherwise the platform default). It is generated on first start (mode
  `0600`) and reused on every later start, like an explicit
  `--server-token-key` file, so `ah login` sessions survive restarts with no
  flag. The default drives everything an explicit file does: bootstrap tokens,
  the stateless-reset key of the fleet listener below, and the session secret.
  An explicit `--server-token-key` always wins. A hub with no API-key
  authentication creates no file and signs no session. The executor gateway
  (`ah server executor-gateway`) never provisions this default, because it
  never generates identity material.
- If the default key cannot be loaded or generated (no state directory can be
  resolved, the file cannot be read or created, or its content is shorter than
  the minimum), startup fails with an error that names the file path and
  `--server-token-key`. The hub does not start without a session key and does
  not fall back to answering the §3.1 exchange with an error.
- A hub with neither `AH_JWT_SECRET` nor a token key (none configured, and no
  API-key authentication) has no session signing key. The §3.1 exchange then
  answers `session_signing_unavailable` (HTTP 503) for every caller, device keys
  included, and its message names `AH_JWT_SECRET` and `--server-token-key` as
  the remedies. Since the default above, a hub that serves the exchange always
  has a key, so this answer is a defensive fallback. A deployment that wants
  the file at another path passes `--server-token-key`; the NixOS fleet-hub
  module sets it declaratively.
- An executor learns that its hub went away in one of two ways, and then
  reconnects with its existing SVID:
  - On SIGTERM or SIGINT the hub closes every fleet connection with a QUIC
    application close (RFC 9000 §10.2) before it exits, whether or not it has
    a token key.
  - After a crash, with a token key (`--server-token-key` or the default of
    §3.3), the fleet listener's QUIC
    stateless-reset key (RFC 9000 §10.3) is derived from the token key and its
    connection IDs are not bound to a per-process key, so the restarted hub
    resets executors' stale connections within one keep-alive interval. A hub
    that crashed without the key cannot be reset by its successor; its
    executors reconnect after the QUIC idle timeout or when their enrollment
    daemon restarts.
- When the fleet listener binds a wildcard address, the fleet certificate also
  names the host of `AH_EXECUTOR_GATEWAY_URL`, so executors can enroll by IP.
- Clients get their own keys (Credential-Threat-Model.md T7): `AH_API_KEYS_DIR`
  holds one key file per client name, next to the shared `AH_API_KEY` (or
  `AH_API_KEY_FILE`, read only if it is a regular file owned by the server's user or by root (root can rewrite any file, so a root-owned key is no one else's choice), which its group may not write or execute and others may not access, and which its group may read only when it is root's and, once symbolic links are resolved, directly in the unit's systemd credentials directory (`$CREDENTIALS_DIRECTORY`, itself root's, writable by no one else and inaccessible to others): a `LoadCredential=` file is root's, mode 0400, and the service user reads it through an ACL whose mask `stat` reports as group read (operator, 2026-11-19: the pin-23 hub refused its own credential and could not start); no agent launch inherits it, `AH_API_KEY`, `AH_API_KEYS_DIR`, `AH_JWT_SECRET` or `AH_VAULT_PASSPHRASE`). Each key file in `AH_API_KEYS_DIR` is held to the same rule as `AH_API_KEY_FILE`, and the directory itself must be owned by the server's user or by root and inaccessible to its group and others (a symbolic link to either is followed, and what it names is checked). A refusal names the file or directory, never its content, and the server does not start. A session exchanged for a named key carries the key's name
  and a binding to its value; removing the key or replacing its value revokes
  that client's key, sessions and refresh grant only. The server reads its keys
  when it starts, so adding, removing or replacing a key takes effect at the
  next hub start; there is no live reload. The NixOS fleet-hub module restarts
  the hub whenever `apiKeyFile` or `apiKeyFiles` changes. Replacing the content
  of a key file at an unchanged path is invisible to NixOS and needs
  `systemctl restart ah-fleet-hub`.
- NixOS: `services.agent-harbor.fleet-hub` (`identity.*`, `byoExecutors`,
  `gatewayUrl`, `rest.*`, `fleet.listen`, `apiKeyFile`, `apiKeyFiles`,
  `maxSessionLifetime`: the session-instance deadline of
  [Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains),
  `AH_MAX_SESSION_LIFETIME_SECS`, 24 hours by default, at most 366 days) and
  `services.agent-harbor.enrollment-daemon.enrollments.<name>.bootstrapTokenFile`,
  which runs `ah login --server … --bootstrap-token-file … --unless-enrolled`
  before the daemon starts (§3.2).
  The module's appliance mode (`dataVolume.*`, `database.backend`,
  `bootstrap.enable`: all state on one volume at `/var/lib/ah`, the first-boot
  bootstrap token a new owner claims the hub with, and the SQLite snapshots) is
  specified in [One-Click-Cloud-Launchers.md](One-Click-Cloud-Launchers.md).

### 3.3.1 HTTPS for the hub

#### Requirements

Decisions of the operator, 2026-11-05, on how clients reach the hub. They
change only by the operator's decision
([Spec-Driven-Development.md § Requirements vs. Design](../ah-lib/guides/Spec-Driven-Development.md#requirements-vs-design)).
The operator's words:

> can we run the hub on port 80 (or 443 by using the metacraft-labs trusted
> root certificates from the infra repo)?
>
> nginx in front of the hub is fine. the metacraft dev root can sign my home
> arpa addresses

Asked whether that also covers the hub's home and NetBird IP addresses, the
operator answered yes, keeping the address-range limits of the development
certificates policy (`metacraft-dev-guidelines` repository,
`policies/environment-domains-and-dev-certificates.md` §2.1 and §4).

##### SHF-REQ1: Clients reach the hub over HTTPS on port 443

✗ Not met.

The hub is reached at `https://<name>.home.arpa` on port 443, and from away
from home at `https://<NetBird address>`. Its certificate is signed by the
metacraft-labs development root that infra already distributes, and names the
hub's `home.arpa` name, its home address and its NetBird address. `ah`, the
LLM proxy and browsers verify it through the system trust store, with no
per-client exception and no `--insecure`.

- _Rationale:_ the API key and the WebUI password stop travelling in plain
  HTTP on the LAN (§3.9 "Secure-context constraint"), and the WebUI gets the
  secure context that passkey sign-in needs (OQ-PWL1).
- _Observed:_ from every fleet host, both of these succeed against the
  system trust store:
  `curl --fail https://<name>.home.arpa/api/v1/version` and
  `ah executor list --server <hub>`. So does the NetBird address from a host
  away from home. A certificate for any other name or address is refused.

##### SHF-REQ2: Port 80 redirects to HTTPS and carries no credentials

✗ Not met.

A request to `http://<name>.home.arpa/` (port 80) is answered with a permanent
redirect to the same path over HTTPS. No client configured by the fleet sends
an API key or a session to port 80: client entries name `https` only, and §3.10
already refuses mixing `http` and `https` addresses in one entry.

- _Rationale:_ a browser typing the bare name lands on the secure origin; an
  API client never relies on a redirect that would have sent its key in clear
  first.
- _Observed:_ `curl -sI http://<name>.home.arpa/` answers 301 or 308 with an
  `https://` `Location`; no `[servers.*]` entry on any host names `http://`
  for the hub.

##### SHF-REQ3: The move to HTTPS is one rollout, and the old port stays until the operator closes it

✗ Not met.

Every place that names the hub's URL moves to the HTTPS URL in one rollout: the
client server entries, the LLM proxy's hub registration and the hub-address
helpers. The fleet QUIC listener (4433) does not change. The plain-HTTP
listener on 39030 stays reachable until the operator approves closing it, so
rolling back is reverting the rollout.

- _Rationale:_ every host config, executor enrollment and the LLM proxy name
  39030 today; a partial move leaves hosts on two URLs for one hub.
- _Observed:_ after the rollout, every enrolled executor is listed connected
  through the HTTPS URL, and nothing outside the hub's own host names `:39030`.

#### Design

The hub serves plain HTTP and has no TLS configuration (§3.9), so TLS is
terminated in front of it, as §3.9 already anticipates:

- **Terminator.** nginx on the hub's host listens on 443 with the
  certificate, and proxies to the hub's REST listener. It passes WebSocket
  upgrades (ACP, terminal attach, noVNC) and long-lived SSE responses through
  without buffering or a read timeout. It redirects 80 to 443. It runs as its own
  user with `CAP_NET_BIND_SERVICE`, never as root, and is the only process
  that can read the certificate's key.
- **Certificate.** A home-network host leaf of infra's development
  certificates (policy §2.1): one row for `<name>.home.arpa` with the host's
  inventory addresses, minted by an org administrator holding the root key. Its key is sealed only to the
  hub's host and installed only there. It expires like every development leaf
  (`leafValidityDays`), and the hub's host runs the daily
  `mcl-dev-certs-health` check, which fails below the threshold.
- **Trust.** Every client host installs the development root into its
  system trust store (infra's dev-certificates module; dotfiles' import of it
  on the operator's own machines). `ah` reads the platform store
  (`rustls-native-certs`), so no client change is needed beyond the URL.
- **Client entries.** `url = "https://<name>.home.arpa"` and
  `fallback_urls = ["https://<NetBird address>"]`: one scheme and port for every
  address of the entry, as §3.10 requires.
- **The hub itself** keeps its REST listener on 39030 during the transition,
  and is later bound to loopback only, behind the terminator, when the
  operator approves.

The NixOS fleet-hub module is unchanged. The terminator, the certificate and
the firewall are host configuration in infra, next to the module's use.

### 3.4 Placement on a SingleUser server

Daemon-enrolled executors advertise the executor-feature catalog
(`os.linux`/`os.macos`/`os.windows`, …) at Hello. On a SingleUser server
`ah agent start --executor <id>` places the session on that executor and
`--requires <feature>` on any executor advertising the feature; an
unsatisfiable request fails listing the connected executors.

The daemon probes before its first Hello and re-probes in the background after
each later one, merging the operator manifest
(`AH_EXECUTOR_FEATURES_MANIFEST`, Executor-Enrollment.md §6.8), which can add
features and mark probed ones `unavailable`. The hub records the inventory per
executor; `ah executor list` projects the OS and architecture from the `os.*`
feature. Placement applies when the hub has BYO executors enabled and the task
is native (`ah agent start --api-base-url …`) and names an executor or declares
`requires`; it reuses the hosted placement path (choice among connected,
owner-admitted executors, durable assignment, dispatch through the command
queue). A task that names neither runs on the hub. A task that names an
executor or declares `requires` and that the hub will not place (BYO executors
are off, or the task is orchestrated) is refused before the task row is
created: the server never accepts a placement request and then runs the task
on its own machine. `--requires <feature>[@<semver-req>]` is repeatable; a
launch without a server refuses it. The refusal is a `409` problem document
whose `errors` list `connectedExecutors` (each with its advertised features)
and `unmet`; when BYO executors are off, `unmet` names the disabled
placement.

### 3.5 Session commands, attach, and multiplexer placement

Every session command (`agent start`, `session list|view|attach|logs|watch|prompt|stop`)
accepts `--server <NAME|URL>`, resolves catalog entries and authenticates with
the entry's session or API key, including the attach WebSocket.

- **One resolver.** `--server` (and `--remote-server`, which now also accepts a
  catalog name) is resolved by the function `ah login --server` uses: a
  `[servers.<name>]` name, or a URL, which is matched against the catalog by
  URL. An unknown name fails with the `ah servers add` line that registers it.
  `--server` wins over `--remote-server`; `--api-base-url` / `AH_API_BASE_URL`
  still wins over both (Remote-Mode.md §4).
- **Which credential.** In order: an explicit credential on the command line
  or in its environment (`--api-key`, `--bearer-token`, `AH_API_KEY`, …), the
  session `ah login` stored for the server's URL, the catalog entry's API key
  (`Authorization: ApiKey`), none. It is presented on every request of the
  command, including the `Authorization` header of the attach WebSocket
  upgrade. A `401` names how to authenticate (`ah login --server …`, or an
  `api_key_file` in the catalog entry) instead of reporting "no such session".
- **Session renewal.** A stored session whose access token is past its expiry
  (the recorded expiry, else the token's own `exp` claim) is renewed before the
  first request; one the server refuses with `401` is renewed and the request
  retried once. A client that lives longer than its token (the daemon's
  connection to a hub) checks again before every request: a bearer token whose
  `exp` is past, or within 30 s, is renewed before it is presented, so no
  request (a reply on the daemon channel among them, whose streamed body cannot
  be sent again after a `401`) goes out with a token that expires on the way. The endpoint follows how the session was obtained, which the
  session store records (`kind`): an OSS API-key session uses the
  `refresh_token` grant at `POST /api/v1/auth/token` (§3.1), a hosted platform
  session `POST /api/v1/auth/refresh`; a session stored before `kind` existed
  is an OSS session when its refresh token carries `token_use = oss_refresh`
  (an OSS server answers the hosted endpoint with `401`, so the response alone
  cannot tell), and otherwise tries the platform endpoint and falls back to the
  grant when the server does not serve it. Every grant returns a pair distinct from every earlier one,
  even two grants for one subject in one second (each OSS token carries `iat` and a per-grant `jti`,
  RFC 7519 §4.1.6–4.1.7), so a renewal is observable. The new pair replaces the old one in one atomic write, under
  the session store's lock and after re-reading the store, so concurrent
  commands neither lose each other's sessions nor spend one refresh token
  twice. A refused refresh fails the command with
  "… could not be renewed (…); run `ah login --server <NAME|URL>` to sign in
  again", and the stored session is left as it was.
  Every request of the command renews this way, not only its JSON calls: the
  session event stream (`session view`, `attach`, `logs --follow`), whose
  `401` on connecting, or on a caller's reconnect, renews once and connects
  again from the same cursor; the file, blob, export and download endpoints;
  and the attach WebSocket upgrade. The renewal names the credential the
  refused request actually presented, so concurrent requests renew once.
- **`ah exec` and its workflow scripts.** A workflow script is handed
  `AH_SDK_TOKEN`, the task-scoped credential its SDK calls need, and
  `AH_REST_BASE_URL`. A REST credential is handed down only when the user gave
  `ah exec` one explicitly (`--api-key`, `--bearer-token` or one of their
  environment variables), in the variable of its scheme: an API key as
  `AH_API_KEY`, a bearer token as `AH_BEARER`, with the other credential
  variables cleared so the script's `ah` presents exactly that one. The
  session `ah login` stored and the catalog entry's API key are not handed
  down (Credential-Threat-Model.md T4b-4): an `ah` sub-tool the script runs
  resolves them itself for `AH_REST_BASE_URL`, with renewal, while a copy in
  the environment would be readable by every process of the run (including
  programs an agent authored) and could not be renewed. To hand a script a
  credential anyway, give it explicitly.

**The executor's recording credential.** A session placed on an enrolled
executor (§3.4) records there and uploads its recording to the hub
(`POST /api/v1/sessions/{id}/recording/append` and `/finalize`). The executor
holds no REST credential of the user's and must not: what it holds is its
enrollment, the SVID its fleet connection to the hub is authenticated with
(Executor-Enrollment.md §2). The upload's credential is derived from that:

1. When the run starts, the executor asks the gateway, on a fresh stream of its
   SVID-authenticated QUIC connection, for a token for that one session
   (`IssueRecordingUploadToken { sessionId }`). The gateway takes the executor
   id and organization from the connection's verified certificate, never from
   the message, and issues a token only when the hub's durable placement row
   (`hosted_executor_assignments`) places that session on that executor;
   every refusal is answered identically and audited on the hub. A dedicated
   hosted gateway's login holds no grant on that relation: it asks the
   SECURITY DEFINER predicate `executor_session_placement_is_live()`, which
   also requires the placement to be live (`assigned` or `running`)
   ([Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#security-definer-resolvers)).
2. The token is an HS256 JWT (`scope = recording_upload`, the session id, the
   executor id, the organization, a one-hour expiry), signed with a key
   derived (HMAC-SHA256, domain-separated) from the hub's session signing
   secret — `AH_JWT_SECRET`, or the secret derived from `--server-token-key`
   (§3.3). It never validates as a user's access or refresh token.
   **A hub without a session secret** (no `AH_JWT_SECRET`, no
   `--server-token-key`, and no API-key authentication, which provisions the
   default token key of §3.3) signs with a random key that lives only as long as
   the `ah server start` process, shared by its fleet gateway and its REST
   stack, and logs that it does so at startup. Recordings still reach the
   hub; tokens issued before a restart are refused after it and the executor
   asks for new ones (step 4). A dedicated gateway process with no in-process
   REST stack and no session secret issues none, because no REST replica
   could verify a key of its own; it warns at startup, and each refusal is
   audited.
3. The executor presents it as `Authorization: AhRecordingToken <token>`, a
   scheme of its own. A single-user hub accepts the scheme on exactly the two
   recording routes of the session the token names, and the handlers re-check
   at use time that the session is still placed on the executor the token was
   issued to. One more route admits it, for a continuation the hub placed on
   the executor to resume an archived session (Fleet-Session-Archive.md §5,
   "Executor targeting"): `GET /api/v1/sessions/{id}/recording?format=ahr`
   of the one session that continuation continues (`continues_from`), while
   the continuation is still placed on that executor and its run has not
   ended. Any other route, any
   other session, or a session placed elsewhere since, is refused. The hosted
   platform does not accept this scope (the `session_import` scope below is
   accepted in both modes).
4. When the hub refuses an expired token (or after a hub restart), the
   uploader asks for a new one over the enrollment's connection that is live
   then, and retries once. A refused request is terminal for that session's
   upload, so a hub that cannot issue tokens costs one round trip, not the
   shutdown flush's deadline.

The same token has a second scope, `session_import`, for importing the
executor's native agent sessions as recorded sessions
([Fleet-Session-Archive.md §3](Fleet-Session-Archive.md#3-import-flow),
"Authentication"). The executor asks for it with `IssueSessionImportToken`
(no fields); it names no session and carries the SVID's `owner_user_id`. Single-user
and multi-tenant servers accept it on `POST /api/v1/sessions/import` and on
the recording routes of the sessions that executor imported, and nowhere
else. `ah session import --upload`, which runs as the user, obtains it from
the enrollment daemon over its control socket (`{"verb": "import-token"}`),
which asks over the enrollment's live connection.

So the credential can append to and finalize the recordings of sessions
placed on that executor and nothing else, it lives at most an hour, and no
long-lived secret is copied to the executor. mTLS with the SVID on the REST
upload itself was not chosen: the hub's REST listener does not verify client
certificates (it may serve plain HTTP, or sit behind a reverse proxy that
terminates TLS), so the SVID would not reach the code that authorizes the
upload, while the fleet connection already verifies it end to end.

**Attach is the primary way to observe and drive a session.** Agent Harbor
runs the third-party agent under a PTY it controls, so `ah session attach`
connects to that PTY from outside, like a tmux client attaching to a session:
the agent's own full-screen TUI is repainted in the attaching terminal and
keystrokes go to the agent. This is a different thing from
`ah session logs --follow` / `ah session watch`, which stream a read-only text
feed; a log viewer cannot show or drive a full-screen TUI. Attaching works for
sessions on any executor of any server the client can authenticate to;
several clients may attach to one session (Session-Sharing terminal join);
`--read-only` attaches without input.

**Placement in the user's multiplexer** reuses the existing multiplexer layer
([TUI-Multiplexers-Overview.md](Terminal-Multiplexers/TUI-Multiplexers-Overview.md))
and the same `SplitMode` → placement algorithm the TUI dashboard's session
launcher uses, so no multiplexer is special-cased:

```
ah session attach <SESSION_ID> [--server <NAME|URL>] [--read-only]
                  [--split <none|horizontal|vertical|auto>]
                  [--title <TITLE>] [--multiplexer <MULTIPLEXER>]
ah session attach --running [--executor <ID>] [--server <NAME|URL>]
                  [--split <MODE>] [--multiplexer <MULTIPLEXER>]
ah agent start … --attach [--split <MODE>]
```

- **Without `--split`** the attach runs in the current terminal (today's
  behaviour). Running it inside any multiplexer pane is already a complete
  integration.
- **With `--split`** the attach is opened through the multiplexer backend
  (`--multiplexer`, else `terminal-multiplexer`, else the multiplexer the
  command runs in): `none` opens it in a new full window named after the
  session (`--title` overrides), the natural choice for full-screen agent
  TUIs; `horizontal`/`vertical`/`auto` split the current window (a split that
  cannot be made falls back to a window, as in the dashboard). If a window or
  pane already attaches to that session, it is focused instead of duplicated:
  the placement marks its pane through the multiplexer layer's pane markers
  (`Multiplexer::tag_pane` / `find_tagged_panes`; tmux keeps them as the pane
  option `@ah_attach_session`, zellij as the pane's name, GNU screen as a
  split window's title), and on a backend without markers a `none`
  placement is found again by its window title (`list_windows`), while a
  split there is placed with a warning that it will not be found again (the
  per-backend rules are in [CLI → session](CLI/session.md#ah-session-attach)). The placed
  pane runs the plain `ah session attach [--server <NAME|URL>] <ID>` with the
  server the user named, never a credential on its command line or in its
  environment, so an explicit `--api-key`/`--bearer-token`/`--token` is
  refused with `--split`. Inside tmux the placement goes to the server and
  session the command runs in. One library function
  (`ah_tui_multiplexer::AwMultiplexer::place_task_layout`) holds the placement
  for both the dashboard's launcher and `ah session attach`.
- **`--running`** opens a placement for every running session of the user
  (optionally on one executor) that has none yet — idempotent, so it restores
  "one window per running session" after a reboot. `--split` defaults to
  `none` here.
- **`ah agent start --attach`** starts the session and attaches to it, in the
  current terminal or, with `--split`, through the multiplexer.
- **Lifetime:** detaching (detach key, closing the window, killing the
  attaching client) never stops the session; attaching clients reconnect across
  server restarts.
- On Windows, psmux implements the tmux command set and is expected to work
  through the tmux backend (verified by the Windows milestone); Windows
  Terminal uses its own backend.

### 3.6 Credentials on every executor

A session placed on executor X needs the account's credential on X:

- **Launcher projection (default):** the launching client resolves the account
  from its unlocked vault and projects it to the remote executor over the
  allowlisted channel; the server relays ciphertext only.
- **Executor-local:** X is an enrolled vault device and pulls the sealed object
  itself — required for sessions the server starts on the user's behalf.
  Device enrollment into an existing vault is one command (enroll, pull,
  unlock); the daemon's background sync materializes pulled accounts; deleted
  accounts propagate as tombstones; encrypted-at-rest accounts launch through
  the unlocked vault.

Each of these is specified below. The credential-level rules (what syncs, the
object formats) are in [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md);
the commands are in [CLI/credentials.md](CLI/credentials.md).

#### 3.6.1 Enrolling a device into an existing vault (G2)

`ah credentials device enroll [--server <NAME|URL>] [--device-name <NAME>]
[--passphrase <P>] [--wait <SECONDS>] [--vault-fingerprint <FP>] [--no-pull]`
enrolls the host it runs on as a device of the vault the user's other machines
already share. It needs a session for the server (`ah login`) or a catalog
entry, and no vault on the host. It:

1. generates this host's device keypair and posts an enrollment request (public
   keys, name, fingerprint, self-signature: no secret) to the server's **blind
   enrollment relay**, and saves the request and keypair on this host (below);
2. prints the request's **fingerprint** (`XXXX:XXXX:XXXX:XXXX` and a word
   phrase) and waits, up to `--wait` (default 900 s), for an approval;
3. receives the **grant**, verifies it, joins the vault, protects it with a
   passphrase of **this device's own** (`--passphrase`, `AH_VAULT_PASSPHRASE`
   or a prompt), leaves it unlocked, and pulls (`--no-pull` skips the pull).

**The approval does not have to happen while `enroll` waits.** The passphrase is
asked for before the request is posted, and the request is saved in
`vault/pending-enrollment.json` under the credentials directory (owner-only
file, owner-only directory): the request as posted, the server it was posted
to, the `--vault-fingerprint` pin it was given, and the device keypair, whose
private half is wrapped under a Root Unlock Key derived from that passphrase
(Argon2id with a Secret Key and salt of its own), the protection a joined
device's keypair has in `this-device.json`. When `--wait` runs out, or the
command is interrupted, the request stays on the relay and on the host; the
timeout says so and nothing is withdrawn. A later `ah credentials device enroll`
on the host finds the saved request and resumes it instead of posting another:

- it needs the same passphrase (another one opens nothing and drops nothing; the
  message names the file to delete to start over) and the same server (another
  `--server` is refused with the one to use); the request keeps the name it was
  posted with, and a grant must match the saved pin as well as any given now;
- it asks the relay for the request: **approved**, it joins with the saved
  keypair at once; **still pending**, it prints the fingerprint again and waits
  up to `--wait`, keeping everything when that runs out again; **gone** (the
  relay keeps a request for one hour, and its owner can remove it with
  `DELETE /api/v1/vault/enrollments/{id}`), it deletes the saved request, joins nothing, and says to run `enroll`
  again to post a new one. A relay that cannot be reached keeps everything.

Joining removes the relay entry and the saved request. A grant from a vault
other than the pinned one removes both, as before. A host that holds a copy of
the vault (`vault/umk.json` without being a device) joins that vault only, and
its copy is moved aside to `vault/displaced/<stamp>/` rather than overwritten
(§3.2.2 "A vault on the host that is not this device's own").

A host that should join without anyone running this command declares it
instead (`[servers.<name>] join_vault = true`, §3.2.2): its per-user daemon
posts and resumes the same request through the same code, on every pass, and
shows the fingerprint in `ah login status`.

The approval is the operator's act on a device that already holds the vault:
`ah credentials device pending` lists the waiting requests with their
fingerprints, and `ah credentials device approve <FINGERPRINT>` wraps the vault
key to the one whose fingerprint the operator typed (at least the first 16 hex
digits; it must match exactly one request, and a fingerprint that matches none
approves nothing). The fingerprint is read off the joining machine's screen and
typed on the trusted one; there is no `--yes`, no auto-approval, and no way for
the server to approve. `device list` shows the **vault fingerprint** so that a
joining device can pin it with `--vault-fingerprint`: a grant from a different
vault (a relay answering with a vault of its own) is then refused before
anything is written. Without the pin the joiner cannot tell which vault answered:
it prints the vault fingerprint it joined, to be compared with `device list` on a
trusted device, and the server's relay is trusted to that extent.

The relay (`/api/v1/vault/enrollments`, open server only) stores two opaque
JSON documents per request and never holds the User Master Key:

- the **request** (`EnrollmentRequest`): device id, name, X25519 and Ed25519
  public keys, fingerprint, Ed25519 self-signature;
- the **grant** (`ah-vault-enrollment-grant/v1`): the UMK wrapped to the joiner's
  X25519 key, the inviter's Ed25519 signature over the joiner's keys, the vault
  identity public keys, the identity private keys wrapped under the UMK, and the
  device roster. Ciphertext and public keys only.

Entries expire after one hour, at most 32 are held per owner, and a document is
bounded to 256 KiB. The owner is the one
[Credential-Minting-and-Sync.md § The owner of a relay request](Credential-Minting-and-Sync.md#the-owner-of-a-relay-request)
defines: on a multi-tenant server the requesting account in its organization, so a
device's request is listed, read, granted and removed only by that account's own
devices. The approver re-verifies the request's self-signature and
recomputes its fingerprint from the carried keys; the joiner verifies the
inviter signature, that the grant names its own device, and that the identity
keys open under the UMK. A request that fails any check is skipped or refused,
and the joiner writes nothing.

#### 3.6.2 Background sync materializes pulled accounts (G9a)

The daemon's background sync pass (`AH_VAULT_SYNC_INTERVAL_SECS`, default 300 s)
does what `ah credentials pull` does after its transfer: it opens the pulled
objects with the unlocked vault and writes the accounts into the credential
registry, so a pulled account launches with `ah agent start --account` with no
`pull`. The pass unlocks the vault without a prompt (`AH_VAULT_PASSPHRASE`, the
passphrase file, or the OS keystore); a locked vault only pulls (installing the opaque
ciphertext; a push that meets a conflict has to open the local object), and
materialization waits for a pass that can open it. Every pass
re-applies every registry envelope the vault holds, not only the objects it
pulled, so an object whose materialization failed once is retried by the next
pass instead of staying synced-but-absent. The registry
→ vault reconcile of a `push` is **not** part of the background pass: sealing is
the operator's act (`push`, or the seal `mint`/`add`/`import` perform), and the
daemon never starts fanning out a login that the sync policy or a proxy's
custody keeps local.

**What a pass pushes** (2026-12-01, OBS-M16). A sync pass, the daemon's or
`ah credentials push`'s, uploads an object only when the platform does not
hold it as it is here: it changed locally since the platform last confirmed
it (the ledger's `synced_version`, set when a push is stored or a pull is
installed, differs from its `version`, which every local write bumps), or the
platform does not list it at all (one `GET /api/v1/vault/objects` per pass).
A 409 fetches the platform's copy and resolves the conflict; when both copies
open to the same plaintext, the client takes the platform's copy and version
and pushes nothing. A ledger written before `synced_version` existed pushes
each object once more, and that 409 settles it. Before this, every pass pushed
every object at its local version, which the platform already held: each
push was a 409 and a re-push at the next version, and every bump made the
other hosts pull the object and bump it again (`PUT /api/v1/vault/objects/{id}`
at 0.96/s on the fleet hub, 51 % of it 409).

**Which server and credential** (decision, 2026-10-31). The pass syncs with
the server and presents the credential that `ah credentials pull` without
`--server` would: the configured server (`--remote-server`, `remote-server`,
`AH_REMOTE_SERVER`/`AH_REST_BASE_URL`, or the single enabled
`[servers.<name>]` entry), authenticated by that catalog entry's API key
(`Authorization: ApiKey`; `api_key_file`, else `api_key`) when it has one, and
otherwise by the session `ah login` stored for the server
(`Authorization: Bearer`). The daemon starts the pass on every vault device
that holds either credential, so a self-hosted single-user `ah server`,
registered with `ah servers add <name> <url> --api-key-file <file>` and never
logged in to, is synced in the background like a platform. The pass needs no
other credential: an LLM-proxy device token authenticates to the proxy only,
and an executor's enrollment identity (SVID) to the fleet listener only;
neither is accepted by the vault endpoints. A daemon that does not start the
pass logs why once at startup — no server configured, no vault on this host,
or a vault device with no credential for the server, the last naming
`ah servers add … --api-key-file` and `ah login --server` as the remedies.

#### 3.6.3 Deleting an account across devices (G9c)

`ah credentials remove` of an account that this vault has sealed also seals a
**deletion tombstone** under the account's object id (format and rules in
[Credential-Minting-and-Sync.md § Deleting an account across
devices](Credential-Minting-and-Sync.md#deleting-an-account-across-devices)).
The next push uploads it; a pull (or background pass) on another device removes
that device's copy. An account the sync policy never sealed (a rotating login
not opted in, a refused device-bound session) has no object and gets no
tombstone: a skipped or refused credential is never turned into a deletion.

#### 3.6.4 Encrypted-at-rest accounts launch through the vault (G9b)

An account the registry records as encrypted at rest cannot be read at launch
without its passphrase. `ah agent start --account` therefore reads such an
account from the vault object that holds the same credential, when the vault can
be unlocked without a prompt; with the vault locked it fails naming the remedy
(`ah credentials unlock`, or `AH_VAULT_PASSPHRASE`) instead of the bare
"passphrase required". A pulled encrypted-origin account is materialized only
when the pass has the vault passphrase in hand (the `.enc` file is written
under it); a keystore-only unlock reports it `skipped` with that reason.

#### 3.6.5 Launcher projection to a remote executor

`ah agent start --server <S> --executor <ID> --account <A>` places the session
on executor `<ID>` and delivers `<A>`'s credential to it **sealed**, so the
server never holds it:

- The executor host must be a device of the user's vault (§ 3.6.1). Its daemon
  advertises the **`vault.device`** feature (attribute `deviceId`) at Hello; the
  launching client reads it from `GET /api/v1/executors/{id}/features`. An
  executor that does not advertise it fails the launch before any task exists.
- The client reads the account from its registry (through the vault for an
  encrypted entry) and builds the `ah-credential-projection/v1` payload. Only a
  **Claude setup-token** account is projected: it is self-contained, a rotating
  login would be fought over by two machines, and it is delivered as
  environment, never as a file. Any other account is refused with the reason.
  A launch with `--account` and no `--executor` is refused too: a credential
  cannot be sealed for a machine the server has not yet chosen.
- The client seals the payload for the executor's device
  (`Vault::seal_projection`: under the UMK, then under a fresh key wrapped only to
  the executor's X25519 key, bound to a per-launch context). The sealed envelope
  (`device_id`, `context`, hex `envelope`) travels as the
  `agentHarbor.credentialProjection` label of `POST /api/v1/tasks`. The server
  removes the label from the stored labels (it is never echoed), validates its
  shape only, and carries it as the `credential_projection` field of the placed
  `ExecuteAgent` through its durable command queue. It can neither open nor forge
  it.
- The executor opens it before the agent runs, with its own device key (the
  daemon's environment must supply `AH_VAULT_PASSPHRASE`: the device key is sealed
  under the passphrase-derived key, which an OS-keystore unlock does not open),
  checks the payload's ten-minute lifetime and that it is for the agent being
  started, and applies the launch-projection rule: `CLAUDE_CODE_OAUTH_TOKEN` is the
  token and `ANTHROPIC_API_KEY` is blanked, so an API key in the executor's
  environment cannot shadow the subscription token. The run never starts without
  the credential it carries; an executor that cannot open it refuses the run
  with `credentials_refused` and a message naming the remedy.
- The passphrase stays with the daemon: the recorder that starts the agent never
  passes `AH_VAULT_PASSPHRASE` or `AH_VAULT_PASSPHRASE_FILE` on to it (a caller may
  still name them explicitly), so a model-run command on the executor cannot unlock
  the vault with the daemon's own secret.

What this does not protect against: a hub that is also malicious can place its
own session with a copied envelope within the ten minutes and make the agent
print its environment. The envelope is bound to the executor's vault device
(only it can open it, and it refuses one addressed to another device) and to the
per-launch context the launching device chose, but not to the session id: the
server assigns that after the envelope is sealed, so the executor has nothing
the launching device vouched for to compare it with, and a redelivery of the
same placed command (the durable queue, a reattach) must still open. A replay
within the lifetime is therefore an accepted limit, not a defect; the
lifetime is checked against the executor's clock, so clock skew between the
launching device and the executor shortens or lengthens it by the skew. The hub
is the user's own server (§ 1); the guarantee is that no storage, log or relay
on the way holds the credential in the clear.

Withholding `AH_VAULT_PASSPHRASE` from the agent rests on the agent running
under a different OS account from the daemon ([Executor-Enrollment.md
§2.3.3](Executor-Enrollment.md#233-the-identity-an-agent-session-runs-as): the
daemon's own account is never the session's): a process of the
same account could read the daemon's environment through `/proc`. Every spawn
backend of the recorder withholds the variables, the PTY backends and the
Windows piped backend alike.

### 3.7 Configuration on every OS

`user-config-location` and compare-and-swap configuration writes are specified
in [Configuration.md](Configuration.md); this campaign implements them because
a fleet is typically configured from one dotfiles repository on every OS.

### 3.8 A desktop workstation as the interface to the fleet

One workstation — typically the operator's desktop — is where they watch and
steer the whole fleet graphically. It works in **Connected Servers mode**
([Remote-Mode.md](Remote-Mode.md) §1, §3; [Auto-Daemonization.md](Auto-Daemonization.md);
milestones `2026-09-25-Federated-Remote-Daemon`): the workstation's **local
daemon** — the one it runs anyway to feed the tray — holds a persistent,
authenticated connection to the hub (`[servers.<name>]`, signed in with §3.1),
and is the only thing every local surface talks to: the tray/menu-bar icon,
the desktop app and its local WebUI, the TUI and the CLI. Through it the
workstation:

- **sees every session in the fleet** (coarse lifecycle sync from the hub, with
  origin badges for server and executor), and raises a session to its full
  event and PTY stream when a local UI opens it;
- **attaches to, prompts, stops and inspects** any fleet session through the
  daemon's routing table — the local WebUI terminal panel and `ah session attach`
  drive the remote PTY exactly as for a local session;
- **launches tasks on the fleet**: a task started locally (CLI, TUI, desktop
  app) with a fleet target is created on the hub and placed on the chosen
  executor or on one with the required features (§3.4);
- **receives notifications** for fleet sessions (completion, needs input,
  login requests) in its tray channel and as OS notifications;
- is **set up once**: the desktop app's first-run wizard adds the hub (URL plus
  API key or API-key file), signs in, and sets the resident modes (the
  workstation may or may not also accept remote tasks).

The hub's own WebUI (every `ah server` serves it) remains available for
browsers without a local daemon, behind a browser sign-in (§3.9).

As implemented (M13): the daemon's connection to the hub authenticates with the
catalog entry's `ah login` session (renewed through the refresh grant) or, without
one, its API key (`api_key_file`), through the same resolution as `--server`
(§3.5). Its index of the hub's sessions carries each session's origin — the
catalog name and the enrolled executor it runs on — from the hub's lifecycle
feed, and follows status changes as the hub records them. `ah session attach`,
`stop`, `prompt`, `diff`, `timeline` and `view` of a fleet session need no
`--server`: the daemon routes them to the hub, and for an attach opens the hub's
terminal WebSocket itself and hands the CLI the terminal over its control socket
([Remote-Mode.md §3.2, §3.5](Remote-Mode.md#35-transparent-cli-brokering)).

As implemented (M14): launching on the fleet.

- **The local daemon creates the task on the hub.** Its REST API (the one the
  local WebUI talks to) lists the connected servers
  (`GET /api/v1/fleet/servers`) and each one's executors
  (`GET /api/v1/fleet/servers/{name}/executors`, the server's own
  `GET /api/v1/executors` read over the daemon's pooled connection). A task
  whose labels name a connected server (`agentHarbor.server`) is created on
  that server over the same connection, with the catalog entry's credential,
  before anything is admitted or prepared locally; the label is removed, the
  executor label (`agentHarbor.executorId`) and `requires` are kept, and the
  server places the task (§3.4). The response lists each session's origin
  (`origins`: server and executor). A server with no connections refuses such
  a task (`400`) instead of running it itself. The TUI's launch options
  **Fleet** choice (`default`, `<server>`, `<server>/<executor>`, offered from
  the daemon's `GetFleetTargets`) is carried by `LaunchTask`, which the daemon
  creates on the server the same way.
- **The local WebUI new-task form** (Advanced Launch Options) offers _Run on_
  (this machine or a connected server), _Executor_ (the server's choice or one
  of its executors) and _Required features_; a session launched there is
  reported with its server and executor; the local session list then shows it
  too (M15, below).
- **Per-agent launchers and `ah session new`** take `--server <NAME|URL>` with
  `--executor` / `--requires` (the shared `CommonAgentFlags`), resolved by
  `server_access::resolve_server_access` exactly as `ah agent start --server`:
  the launch is one REST call to the server, with nothing recorded, detached or
  provisioned locally.
  The recorded launch of a session is the exception: a launch with
  `--no-record` that runs under a recorder reporting its session to a task
  manager (`AH_TASK_MANAGER_SOCKET` and `AH_SESSION_ID` set, as for the
  launcher a server's executor records, or a launcher's own re-run under its
  recorder) runs on this machine and does not take an ambient
  `AH_API_BASE_URL` as its target; `--server` on its command line is one.
  The agent's own launches carry no `--no-record` and keep the ambient target
  (the Manager's `ah claude --label ah.conversation=<id>`,
  `specs/Manager-Agent.md` FM-REQ52). _Approved 2026-12-05 by ZK (FM25 S5:
  pin only the executor's recorded launch)._ The rule identifying that launch
  (`--no-record` with the two variables) is approved too (_Approved 2026-12-06 by ZK (FM25 fleet scheduler, claims and relayed decisions)._).
- **The executor summary** of any server with BYO executors enabled counts its
  live enrolled executors (gateway leases), by the OS their `os.*` feature
  advertises, as the inventory lists them.
- **A task without a repository** (no `repo.url`, no `workspacePath`, no
  starting point) runs in a scratch workspace created for it:
  `<root>/<task id>` on a server that runs it itself, `<root>/<session id>` on
  the enrolled executor it is placed on (as the session's account, under its
  data directory, when the session drops privileges). The root is
  `AH_SCRATCH_WORKSPACES_DIR`, else `AH_HOME/scratch-workspaces`, else
  `<data dir>/agent-harbor/scratch-workspaces`; the directory is owner-only and
  kept after the session.
- **Hosted-only WebUI routes** (the admin plane, the tenant portal's hosted
  pages) render a "not available on this server" page outside a hosted
  deployment.
- **The enrollment daemon serves the terminal attach.** Its fleet connection
  carries pull-RPC frames (length-prefixed JSON) and, now, the hub's bare-JSON
  `AttachSessionTerminal` stream; the first four bytes tell them apart (a JSON
  object's read as a length exceeds the 8 MiB frame limit). The attach stream
  is served by the code `ah agent enroll` executors use, and a placed session's
  recorder listens where it looks (`AH_SOCKET_DIR`, else
  `$XDG_RUNTIME_DIR/agent-harbor`, `<session id>.sock`). The hub routes the
  terminal WebSocket of a placed session to the executor its placement names,
  so `ah session attach` (plain, `--split`, `--running`) reaches it.

As implemented (M15): fleet sessions in the local WebUI.

- **The merged session list.** The daemon's REST API lists the sessions of
  its connected servers together with its own, from its lifecycle index
  (`GET /api/v1/sessions`, sorted, paged and counted together; a status or
  agent filter applies to both; a task's or project's list has no fleet
  sessions). A fleet session carries its origin as the labels a launch on the
  fleet is addressed with: `agentHarbor.server` (the catalog name) and
  `agentHarbor.executorId` (the enrolled executor). Its `/events` stream sends
  its status as the index records each change, so the WebUI's session cards
  follow it live without raising it; `GET /api/v1/sessions/{id}` answers the
  hub's own view of the session (prompt included) with the origin added. A
  session id two catalog entries both list is listed once.
- **Origin badges.** The WebUI session card shows a fleet session's server and
  executor (and titles a session listed without a prompt by its server); the
  dashboard's task view lists, below the tasks, every session none of them
  shows: the fleet's sessions, and on a hub the direct sessions its hosts
  registered (WebUI-PRD.md, "Sessions beside tasks", operator decision of
  2026-11-05).
- **The terminal panel.** A fleet session's terminal WebSocket on the daemon
  is bridged to the session's terminal on the hub, opened by the daemon's
  terminal opener (the transport `ah session attach` uses through the daemon,
  M13) with the catalog entry's credential; the browser talks only to the
  daemon and never holds the hub's credential (a failed attach is answered
  with the opener's reason, which can name the hub's URL but never the
  credential). While the panel is open the session is raised to its full
  event and PTY stream (Federated-Remote-Daemon M2's elevation lease), held
  until the socket closes, normally or not, and closing it lets the session
  fall back to lifecycle tracking. The daemon pings the panel every 20 s and
  ends the relay, releasing the lease, after 45 s in which the panel sent
  nothing, not even a Pong, so a half-open connection does not hold the
  session raised. The panel's
  **Watch only** toggle reopens it as an observer (`mode=observer`), which the
  daemon, the hub and the executor each enforce. An ended fleet session has
  no live terminal: its panel plays the hub's `/pty` stream, which the daemon
  relays through the same elevation.

Verified on `agents` (2026-10-13, a test OSS hub with one enrolled executor):
work requested for an enrolled executor runs on the hub because the
enrolled-executor placement is hosted-only (`handlers/tasks.rs`); the executor
summary counts enrolled executors only in hosted mode
(`handlers/executors.rs`); the WebUI new-task form sends a fixed local runtime
and no executor (`webui/app/src/contexts/DraftContext.tsx`); tasks without a
repository fall back to a non-existent `/tmp/workspace`; hosted-only routes
crash in OSS. Most WebUI pages otherwise work against an OSS server.

### 3.9 Browser access to the hub's WebUI (optional)

For browsers without a local daemon (another computer, a phone), the hub's
WebUI needs a sign-in. Before step 2a, the single-user hub offered the
WebUI only the one-time `ui-login` cookie (SDS5), which covers the data
endpoints and nothing else; a hub with REST authentication configured
accepted only an `Authorization` header on every other route, so a browser
could not use the WebUI at all. The login page was platform-only. Step 2a
(password sign-in, below) fills that gap for the single-user hub.

**Sign-in methods of the OSS single-user hub (PWL).** The hub's WebUI offers
two sign-in methods. They end in the same cookie session, described under
"Session" below, so a browser signed in by either method has the authority of
the hub's single owner and no more.

- **Password (step 2a, specified here).** One operator password for the
  single-user hub.
  - **Set** with `ah server set-password` ([CLI/server.md](CLI/server.md)).
    There is no first-sign-in setting: a password taken from a browser on the
    home LAN would let any host on that LAN claim the hub before its owner does.
  - **Stored** only as an Argon2id PHC string, in `webui-password.json` beside
    `daemon.sqlite` (the directory `step-up-factors.json` lives in), owner-only
    (mode `0600`), written atomically. The format is
    `{"version": 1, "passwordHash": "$argon2id$…"}`; unknown fields are refused.
    The hash comes from `ah_auth::hash_password`: Argon2id with the OWASP
    parameters it sets (memory 19456 KiB, 2 iterations, 1 lane) and a 16-byte
    salt from the operating system's random source. The parameters are inside
    the string, so they can be raised later and existing hashes still verify.
  - **Never** written in plaintext, logged, echoed, or passed in an argument or
    an environment variable. The hash alone is not a usable credential.
  - **Length:** at least 12 characters and at most 1024 bytes.
  - **Verification** uses `ah_auth::verify_password`, which compares in constant
    time, and runs off the async workers. The file is read at every sign-in, so
    `set-password` takes effect without a restart. A missing file, a corrupt
    file, or no password set all verify against a fixed dummy hash, so the
    response time does not show whether a password is set.
  - **Endpoint:** `POST /api/v1/auth/password/session` with the JSON body
    `{"password": "…"}`. JSON only: a cross-site form cannot send it. A request
    whose `Sec-Fetch-Site` is `cross-site` or `same-site` is refused with `403`.
    In `password` mode success is `204` with the session cookie. In
    `password+passkey` mode success is `200` with `{"ticket": "…", "next":
    "passkey"}` and no cookie; the ticket is redeemed only by the passkey step
    below. In `passkey` mode the endpoint is `404` (`sign_in_method_not_offered`),
    and so is `password+passkey` mode when no relying party is configured, since
    no ticket could be redeemed. A wrong password, an unset
    password, a corrupt file and a password over 1024 bytes all get the same
    `401` body, `{"error": "invalid_password", "message": "the password was not
recognized"}`. (Superseded on 2026-11-05 by
    [SETPW-REQ3](CLI/server.md): an unusable password answers
    `password_not_set`.)
  - **Throttling** is per client address, keyed on the socket's peer address
    and never on an `X-Forwarded-For` the client chooses; behind a proxy listed
    in `webui.trusted-proxies` it is the address that proxy appended
    (WebUI-PRD WSIGN-REQ5). After each failure
    the next attempt from that address waits 1 s, then 2 s, 4 s and so on, up to
    5 minutes. Only one attempt per address runs at a time, so parallel guesses
    from one address are not counted separately. A throttled request gets `429`
    with `Retry-After` (whole seconds) and the same body whether or not a
    password is set. Requests whose peer address is unknown share one bucket.
    The throttle is in memory, so a restart clears it. It tracks at most 1024
    addresses; when full, a new address is refused with `429` until an entry
    expires (idle for an hour).
  - **Not in the URL, not in the browser.** The password is sent only as the
    body of a same-origin `POST`, from the WebUI's sign-in form at the
    `/auth/password` page. The form clears the password when it submits, and
    nothing is stored (no `localStorage`, no cookie). The page is served in
    local mode; `/auth/login` keeps its platform-only behaviour.
- **API key (kept).** The hub's shared key (`AH_API_KEY` or `--api-key`, §3.1)
  keeps working unchanged as an `Authorization: ApiKey` header for every
  client, including `ah login` (`POST /api/v1/auth/api-key/session`), and a
  client entry `[servers.<name>]` with `auth_mode = "api_key"` is unchanged.
  Step 2a does not add a browser form that takes the API key: a key typed into
  a web page is readable by every script the page runs. The API key remains the
  credential that reaches the hub when the password is lost, through `ah` on
  the hub's own computers.
- **Passkey (WebAuthn, step 2b).** A passkey is a platform or hardware
  authenticator credential bound to the hub's public origin. Its rules:
  - **Relying party.** The RP ID is the assigned home name, `<name>.home.arpa`,
    and the RP origin is `https://<name>.home.arpa` (no port). Both come from
    one value, `webui.assigned-name` in the user configuration (see the
    `webui.sign-in` and `webui.assigned-name` keys under OQ-PWL2 and OQ-PWL1
    below). The hub never takes them from a request, from `Host`, from
    `X-Forwarded-*`, or from the OS hostname. When the value is absent or is not
    a DNS name under `home.arpa`, the hub offers no passkey sign-in and no
    passkey enrolment; the password path is unchanged. The source that renders
    `webui.assigned-name` is pending (OQ-PWL1).
  - **Secure context (OQ-PWL1).** The origin is `https`, so a browser runs the
    ceremony only when it reaches the hub under that name over HTTPS. The hub
    serves plain HTTP on its own listener (it has no TLS configuration), so a TLS
    terminator must front it. Whether browsers trust that certificate is an
    operator decision, not made here.
  - **Enrolment.** A passkey is registered from the WebUI, at `/auth/passkey`,
    by a browser that already holds a WebUI session. An API key or a login code
    does not enrol a passkey (the hub refuses them on these routes), because a
    passkey is a sign-in factor. The first passkey is enrolled while the hub is
    in `password` mode, and the operator then changes the mode. Enrolment is
    offered in every mode once a relying party is configured.
  - **Ceremony checks.** Registration (`webauthn.create`) and sign-in
    (`webauthn.get`) check: the challenge is one the hub issued, unused, and not
    older than five minutes; `clientDataJSON.type`; the origin equals the RP
    origin exactly; `rpIdHash` equals SHA-256 of the RP ID; the User Present and
    User Verified flags are set. Assertions are ES256 (COSE `-7`, P-256) only,
    and the signature covers `authenticatorData || SHA-256(clientDataJSON)`.
    Attestation statements are not verified: the hub trusts no attestation root,
    because it needs only the key the same authenticator signs with later.
  - **Stored (public material only).** `webui-passkeys.json` beside
    `daemon.sqlite`, owner-only (`0600`), written atomically. Each entry holds
    the credential id, the SEC1 public key, the signature counter, a nickname,
    the creation time and a `disabled` flag. No private key, no shared secret,
    no challenge and no session is stored. The format is
    `{"version": 1, "passkeys": [...]}`; unknown fields are refused.
  - **Counter.** A signature counter that does not increase, when either the
    stored or the presented value is non-zero, disables that credential
    (`disabled: true`), refuses it from then on, and is logged to the audit
    target for the operator. Enrolling it again is the way back.
  - **Endpoints.** `GET /api/v1/auth/webui/sign-in` reports the mode, whether
    each sign-in method is offered, and whether enrolment is offered (`enrol`;
    no session). `POST /api/v1/auth/passkey/sign-in/options`
    returns a challenge and the enrolled credential ids (no session).
    `POST /api/v1/auth/passkey/sign-in/session` takes `{"ticket"?, "credential"}`
    (ticket required in `password+passkey` mode) and answers `204` with the
    cookie, or `401 invalid_passkey` with no detail. `POST
/api/v1/auth/passkey/registration/options` and `POST
/api/v1/auth/passkey/registration` need a WebUI session. The sign-in routes
    are `404` when passkey sign-in is not offered; the enrolment routes are `404`
    when no relying party is configured. The sign-in routes are exempt from the
    tenant middleware, as the password route is; the enrolment routes are
    human-UI-only (`crate::data_auth::is_human_ui_route`).
  - **Challenges.** Held in memory: 32 random bytes each, single use, five
    minutes to live, at most 64 outstanding. A restart discards them.

**Configuration (step 2b).** Two keys under `[webui]` in the user
configuration (`crates/ah-cli/src/webui_sign_in.rs` reads them):

- `webui.sign-in`: `"password"` (default), `"passkey"` or `"password+passkey"`.
  An unrecognized value is read as `"password+passkey"`, the stricter mode, and
  logged, so a typo never drops the second factor. In `passkey` or
  `password+passkey` mode with no relying party, no passkey is offered and the
  password step is refused too (no ticket is issued), so the hub accepts no
  sign-in until the name is set or the mode is changed. A configuration that
  fails to load is read as `password+passkey` with no relying party, so a load
  failure never drops the second factor.
- `webui.assigned-name`: the home name assigned to this hub, `<name>.home.arpa`.
  It is the only input to the RP ID and origin (OQ-PWL1). Its rendering source
  is pending. Until it is set, passkey sign-in and enrolment are off.

**Session.** A password sign-in mints a WebUI session of its own kind
(`password-session`) in the daemon's UI credential store (`crate::data_auth`).
A passkey sign-in mints the same kind of session, after its own checks, and
in `password+passkey` mode a session exists only after both factors:
256 random bits, kept only as a SHA-256 digest. The digest is persisted in the
server's database, so the session outlives a restart, and it can be revoked
([WebUI-PRD WSIGN-REQ3](WebUI-PRD.md)). Its lifetime is browser-length or,
with "Keep me signed in", days, and slides on use (WSIGN-REQ4). The cookie
is `ah_ui_session=<secret>; HttpOnly; SameSite=Strict; Path=/`, with
`Max-Age` only for a kept session and `Secure` when the request came over
HTTPS through a trusted proxy (WSIGN-REQ5). Every outcome is logged and
counted (WSIGN-REQ6). The cookie authorizes:

- the data endpoints; and
- every other REST route of the single-user hub, as the owner, for a request
  that carries **no** `Authorization` header. A session redeemed from a
  one-time link (`ui-login`) is a web session too and has the same reach
  (SETPW-REQ4, superseding "does not gain the other routes").

A cookie request that is not `GET` or `HEAD` needs `Sec-Fetch-Site:
same-origin`, which only the WebUI's own page sends, so a request with `none`
(a typed address) cannot change anything; a request from another site is
refused for every method. A request **without** the header can change state
only through the plain-HTTP fallback below. Step 2a has no separate CSRF
token: `SameSite=Strict`, the JSON-only login and this Fetch Metadata check
(or the fallback's `Origin` check) together stand in for one. Setting the password over the admin API ends every
WebUI session; writing it to the hub's file does not (SETPW-REQ2,
WSIGN-REQ3). `POST /api/v1/auth/webui/sign-out` ends the cookie's own
session.

**Plain-HTTP fallback: the `Origin` check.** Decision of the operator,
2026-11-14: "Both: Origin now, HTTPS next." A browser sends Fetch Metadata only
to a potentially trustworthy origin (HTTPS or `localhost`;
[Fetch Metadata](https://www.w3.org/TR/fetch-metadata/#sec-fetch-site-header),
[Secure Contexts](https://w3c.github.io/webappsec-secure-contexts/#is-origin-trustworthy)).
The hub's WebUI is served on plain HTTP on the home LAN, so its own requests
carry no `Sec-Fetch-Site`, and under the rule above every change the WebUI made
there was refused: the viewing heartbeat on every task page, approvals,
prompts, stop and priority. So, for the routes beyond the data endpoints, a
cookie request that is not `GET` or `HEAD` and carries **no** `Sec-Fetch-Site`
is admitted when its `Origin` header exactly equals the hub's own origin:
scheme, host and port, compared as an origin
([RFC 6454 §4](https://www.rfc-editor.org/rfc/rfc6454#section-4)). The hub's
origin is the request's `Host` with the scheme the hub was reached over:
`https` only through a trusted TLS proxy (WSIGN-REQ5), `http` otherwise. A
missing `Origin`, `Origin: null`, or any other origin is still refused, and a
request that does carry `Sec-Fetch-Site` is judged by that header alone. A
browser sends `Origin` on every request that is not `GET` or `HEAD`
([Fetch § Origin header](https://fetch.spec.whatwg.org/#origin-header)), and a
page on another origin cannot set it, so this check stands in for the Fetch
Metadata one where the browser omits it. The data endpoints' state-changing
routes (step-up, factor enrolment) keep requiring `Sec-Fetch-Site:
same-origin`. The fallback is removed once the hub is reached over HTTPS
([SHF-REQ1](#shf-req1-clients-reach-the-hub-over-https-on-port-443)), where
the browser sends Fetch Metadata again.

**Secure-context constraint (passkeys).** A browser runs WebAuthn only in a
secure context: HTTPS, or `localhost`. The hub's WebUI is served on plain HTTP
on the home LAN, so a passkey cannot be registered or used there. Passkey
sign-in therefore requires the WebUI to be reached over HTTPS (a TLS
terminator in front of the hub, or a certificate the browser trusts) with the
relying-party identifier set to that host name. Until such an origin exists,
the password is the only method. The password does not need HTTPS, so step 2a
is not blocked by this constraint. Over plain HTTP, however, the password
travels in the clear on the LAN. The WebUI shows a warning on a plain-HTTP
origin that is not `localhost`, and the operator should put TLS in front of
the hub before using the password from another computer.

**Scope.** The methods above sign a browser in to the hub. They do not unlock the
credential vault (Platform-Login-and-Credential-Sync.md), and they are not the
platform's user identity (Platform-Commercial.md). Nothing in this section puts a
password or passkey into an executor, a daemon or the sync protocol.

**Open questions.** Both carry a default, recorded here so that the work can
proceed. Neither default is confirmed.

- **OQ-PWL1 (operator): the TLS origin for passkeys.** **DECIDED** by the
  operator: the hub detects the home name assigned to it and uses it as the
  WebAuthn RP ID, with the RP origin `https://<name>.home.arpa`. There is no
  manual entry and no hard-coded host. The name is the assigned name from the
  infrastructure inventory, not the OS hostname. The hub reads it as the
  rendered user-configuration value `webui.assigned-name`. When that value is
  absent or invalid, passkey sign-in and enrolment are off. Consequence: a
  passkey needs a secure context, so the WebUI is reached over `https://`, and
  the hub does not offer passkey sign-in on a plain-HTTP origin.
  **Still pending, not decided:** (a) the source that renders
  `webui.assigned-name` (the inventory owns the name; no reader in the hub yet);
  (b) the browser-trusted certificate for the name: **decided 2026-11-05**, the
  metacraft-labs development root signs `<name>.home.arpa` (§3.3.1), with no
  certificate yet issued. Status: **DECIDED; input (a) PENDING OPERATOR**.
- **OQ-PWL2 (operator): a password alongside a passkey, or either alone.**
  **DECIDED** by the operator: the hub supports the password and the passkey,
  each alone or both together, and whether both are required is the user's
  configuration choice, through `webui.sign-in`:
  - `"password"` (the default, the only method before step 2b): the password
    alone signs in.
  - `"passkey"`: a passkey alone signs in. The password form is not offered.
  - `"password+passkey"`: both factors are required in one sign-in flow (two
    factors). The password step returns a single-use sign-in ticket, five
    minutes to live, which only the passkey step redeems. A session is minted
    only after both pass; a missing or wrong factor is refused.
    The `api_key` method and the one-time `ui-login` code are unchanged in every
    mode.

### 3.10 Server address resolution and fallback

A `[servers.<name>]` entry names one hub by one URL, so a hub reached over
mDNS (`<host>.local`) or a single address has no way to fall back when that
address is unreachable. This section gives an entry an ordered list of
addresses for the same hub.

**Names.** A fleet host is named by its static `<host>.home.arpa` name
(RFC 8375; the home-LAN zone is generated from the infrastructure inventory).
`<host>.local` is not used as a primary name.

**Entry shape.** `url` stays the primary address. `fallback_urls` is an optional
ordered list of further addresses, tried after it. Both are read from the same
`[servers.<name>]` table.

**Validation at load.** Every address of an entry must share its `url`'s
scheme, port and path. A difference is a configuration error. Mixed `http` and
`https` would let a device's hub key be sent in plain text to another host name,
so mixing is refused by default; a per-entry opt-in would be needed, and no opt-in
is specified here. The addresses of one entry are one hub under several names.

**Identity.** An entry's identity is the set of origins of its addresses. A
request made through the entry is confined to that set, not to a single URL.
The UI and logs show the catalog name, never an address.

**Order and attempts.** Addresses are tried in order: `url`, then each
`fallback_urls` entry. Each address has a per-address cap (default 1000 ms,
[OQ-SF2](#oq-sf2)) that bounds connection establishment only: name resolution,
TCP and TLS. An address that accepted the connection has the rest of the caller's
remaining deadline to answer with response headers; the deadline, not the cap,
bounds that wait. Only transport failures (connection refused, connect timeout,
TLS failure) move to the next address.
Any HTTP response is returned to the caller as is, with one exception:
`421 Misdirected Request` may move to the next address, because the hub's proxy
may route by host name. A `401` or `403` is a refusal, never an outage, and is
never retried through another address.

**Typed outcome.** Exhausting the deadline and every address refusing are two
different errors. A caller maps them to different fallback reasons, so the
resolver returns `DeadlineExhausted` and `AllAddressesRefused` as distinct
values. The daemon's connection pool reports them as the distinct failure kinds
`DeadlineExhausted` and `AllAddressesRefused` in a server's `last_failure`.

**Stickiness and re-probe.** The first address that answers is used for later
requests. When it fails at the transport level, the order restarts at `url`.
While a fallback is in use, `url` is re-probed once the re-probe interval has
passed (default 60 s, [OQ-SF1](#oq-sf1)): the next request tries `url` first. If
`url` answers, it is used again. If not, the fallback keeps serving and the
failed probe is not counted as a failure of the entry; the interval restarts.
A re-probe is a health probe of `url`, not a stream open. When a streaming
connection is held on a fallback, a successful probe of `url` makes the pool
reconnect at `url`; the entry stays online throughout, so no presence change is
published. A stream that drops at the transport level restarts the order at `url`
for the next connect.

**Connect path.** The daemon's upstream connection pool (`ah_server::server_pool`)
is the connect path for a catalog entry. Each connection attempt walks the
entry's addresses in the order above and opens the event stream at the first
address that answers. The walk's deadline is the pool's connect deadline (default
3 s, [OQ-SF3](#oq-sf3)), each address's connect is capped at 1000 ms
(connection establishment only, [OQ-SF2](#oq-sf2)), and the header wait is bounded
by the remaining deadline. The pool reports the index of the
address that serves as `address_index` (`0` is `url`), so a status can show
which address serves without revealing one. The one-shot clients that `--server`
commands build (`ServerAccess::rest_client`) still use `url` alone; walking them
is a follow-up, not part of this step. The `ah servers` listing and the pool's
`url` status field still show the primary address, and the pool's "joined the
connection pool" log line carries it; these predate this step and are a follow-up
to make the UI and logs show the catalog name only.

**Streams.** The deadline covers connection establishment only, up to the first
response headers of a stream. Once the stream is open, the resolver never closes
it because the budget ran out; liveness is decided by the consumer's own silence
rule. A reconnect starts the address order again under a fresh deadline.

**Per-host policy.** Only `m1-mini` is configured to use a NetBird address for the
proxy and the home hub, because it travels off the home network. Its entry lists
`<host>.home.arpa` first and the NetBird address second. Every other host lists
`<host>.home.arpa` and its LAN address only, and carries no NetBird address.

**Open questions.**

- <a id="oq-sf1"></a>**OQ-SF1, DECIDED (operator, 2026-11-04):** the re-probe interval is 60 s.
  The operator confirmed the recommended value.
- <a id="oq-sf2"></a>**OQ-SF2, DECIDED (operator, 2026-11-04):** the per-address cap is 1000 ms
  and bounds connection establishment only. The operator confirmed the recommended value. It is
  measured against the 3 s budget of the account-limits reader.
  Input from account-limits AL49 (2026-11-03): its readers apply the cap to
  connection establishment only (name resolution, TCP, TLS), which is what
  the failures that move on above are; an address that accepted the
  connection has the rest of the caller's deadline to answer. A cap on the
  whole attempt would fail every request a healthy hub answers more slowly
  than the cap (a large list, a batch stored before it is acknowledged) at
  every address, and report a slow hub as unreachable. The cost of the
  connect-only reading: an address that accepts and then hangs (a forwarder
  whose hub is gone, a pooled connection whose route died silently) holds
  one request until the deadline, after which the order restarts at `url`.
  1000 ms is ample for a connection on a LAN or a NetBird tunnel; it bounds
  how long a dropped route costs each walk.
  Scope: the cap applies to multi-address entries only. A single-address entry
  (no `fallback_urls`) keeps its existing connect timeout; the 1000 ms cap is not
  applied to it. Decided by the operator on 2026-11-04.
- <a id="oq-sf3"></a>**OQ-SF3 (operator):** the daemon pool's connect deadline,
  default 3 s, the budget of one walk over a catalog entry's addresses. The
  original contract does not name it; the implementer chose it on 2026-11-03 so
  that the 1000 ms cap binds per address. **Pending operator confirmation.**

### 3.11 Executors and clients of other builds

#### Requirements

Decision of the operator, 2026-11-18:

> we need to be smart about hub/client compatibility anyway because we cannot
> guarantees that agent harbor users in the wild will use the latest agent
> harbor version

The protocol rules are in
[REST-Service/API.md § Hub/client version compatibility](REST-Service/API.md#hubclient-version-compatibility)
(HCC-REQ1 to HCC-REQ6); the order in which the operator's own fleet moves
is [Live-Upgrades.md § Canary Rollout](Live-Upgrades.md#canary-rollout). This
section states what they mean for a self-hosted fleet, where the hub and its
executors are upgraded by one person, at different times.

##### SHF-REQ4: The hub shows each machine's build, and treats one outside the window as incompatible, not offline

☐ Not met.

The hub's executor list and its list of connected machines show each one's
Agent Harbor version and API revision (HCC-REQ2). An executor whose revision
is outside the hub's window is listed `incompatible` with both versions and
what to upgrade, not `offline`; placement skips it with that reason, and a
session the operator asks for on it explicitly is refused with the same
message. An executor inside the window is placed on as usual; a task needing a
capability it lacks is placed elsewhere or refused, naming the capability.

Decided (operator, 2026-11-18, adopting the recommendation): the operator's own fleet moves in rings (Live-Upgrades.md § Canary Rollout), so a
hub routinely serves executors one pin older or newer than itself; the window
of HCC-REQ1 is what makes that safe, and this requirement is how the
operator sees it.

A user's own fleet that updates automatically moves in rings too (operator,
2026-11-18: "I guess we can indeed allow our users to apply similar canary
updates when they have configured their agent harbor fleets for automatic
updates"). Its hub's update policy, rings and automatic promotion are in
[Live-Upgrades.md LU-REQ17](Live-Upgrades.md#lu-req17-a-users-fleet-with-automatic-updates-can-roll-out-in-rings)
and § Canary Rollout, "User fleets"; this requirement is what its
administrator sees of the hosts a rollout has not reached yet.

- _Rationale:_ an executor the hub cannot use looks, today, like one that
  is down, and the operator looks for the wrong cause.
- _Observed:_ `ah executor list --server <hub>` on a fleet end-to-end
  harness with an executor of a build below the hub's floor shows it
  `incompatible` with both versions; a task with `fleet.requiredHosts`
  naming it is refused with that reason.

## 4. Platform split

Most of the work is OS-independent and is developed and tested on Linux. Only
these parts need a specific OS:

| Part                                                                                                                                      | Needs   |
| ----------------------------------------------------------------------------------------------------------------------------------------- | ------- |
| `renamex_np(RENAME_SWAP)` config commit; `/Library/Application Support` system-config path                                                | macOS   |
| Daemon autostart via LaunchAgent; Keychain-backed vault unlock                                                                            | macOS   |
| `session attach --split` under psmux (tmux backend) and Windows Terminal; daemon autostart via `HKCU\…\Run`; `ReplaceFileW` config commit | Windows |

## 5. Related tracks

Product work that follows from the same threat model
([Credential-Threat-Model.md](Credential-Threat-Model.md)) and is scheduled
after this campaign:

- **Key custody** — non-exportable keys, where a device signs or derives and the
  secret never reaches the application: an adapter interface with TPM 2.0,
  YubiKey (FIDO2 `hmac-secret`/PRF, PIV, OATH), PKCS#11 and Secure Enclave
  backends; device-key authentication of executors and clients to the hub
  instead of shared API keys; a token-injecting proxy so agent processes never
  hold bearer tokens; signed hardened-runtime macOS builds.
- **Hard credentials** ([Hard-Credential-Enrollment-and-Transfer.md](Hard-Credential-Enrollment-and-Transfer.md)):
  2FA factors as vault objects, a `2fa code` command, real-origin soft-passkey
  registration, provider acceptance probes, unattended re-login adapters.
- **Alternative and complementary distributed execution models**: alongside
  leader/follower multi-OS orchestration ([Multi-OS-Testing.md](Multi-OS-Testing.md),
  where a leader workspace syncs its tree via Mutagen and fans out commands with
  `ah agent followers run`), two additional multi-machine execution models are
  under active exploration across a fleet:
  1. **Reprobuild distributed builds** — delegating cross-platform compilation,
     testing, and hermetic environment materialization directly to the
     deterministic Reprobuild build/provisioning engine across enrolled fleet
     hosts and shared binary caches without mirroring full working trees.
  2. **Live session and leadership migration across machines** — moving an
     active coding session itself between executors or operating systems via
     authoritative leader handoff (`ah agent command switch-os` in
     [Session-Leadership-Migration.md](Session-Leadership-Migration.md)) or
     cross-machine / cross-harness transcript and state migration
     (`ah session migrate` in [Native-Session-Migration.md](Native-Session-Migration.md)).

## What a server-launched `ah` receives

The server's secrets stop at the server (`ah_proc_contain::server_secrets`). A process it starts
inherits no `AH_*` name containing a secret word, none ending in `DATABASE_URL`, and none of the
list of its other credentials. Two values that a launch of `ah agent start` can need, it is handed:

| Value            | Needed when                                        | From                                                                         |
| ---------------- | -------------------------------------------------- | ---------------------------------------------------------------------------- |
| Vault passphrase | the effective Extension set declares credentials   | `AH_VAULT_PASSPHRASE`, its `_FILE`, or the systemd credential, of the server |
| Platform token   | the effective Extension set holds a paid Extension | `AH_PLATFORM_TOKEN` of the server                                            |

The server asks `ah agent start --print-launch-secret-needs`, with the launch's environment and no
secret, what the launch needs: its effective set is resolved from layers the server does not read.
It writes only that to a pipe and passes the read end as an inherited descriptor named by the
non-secret `AH_LAUNCH_SECRETS_FD`. A launch that needs nothing gets no descriptor. A failed answer
hands over nothing, and the launch then refuses with its own reason.

The handover is part of the server's one managed launch
([Agent-Session-Supervision.md](Agent-Session-Supervision.md) § 3.1). The descriptor and its variable are
set on the spawned process only, after the launch has been projected, so the launch capsule (the
redacted arguments and the environment's names) records neither the values nor
`AH_LAUNCH_SECRETS_FD`, and the attestation compares the same projection. A resumed launch asks for the
launch's needs again and hands them over the same way. The capability probe the managed launch runs first (the agent's
version command, or the ACP adapter's `initialize`, § 6 there) removes what the launch removes,
the server's own secrets included, so the probed binary inherits none of them.

Each `ah` reads the descriptor first thing in `main`, closes it, removes the variable and holds the
values in memory. They are used in-process and never exported. So the agent has neither the values
in its environment nor the descriptor open. `ah agent record` runs its child on a PTY whose
descriptors above stderr are closed, so for that one hop it serves the values once over a socket named by
`AH_LAUNCH_SECRETS_SOCKET` (on Linux an abstract one, so nothing is left on disk; elsewhere in a fresh
owner-only directory), refusing another user and closing after one read or two minutes. A runner
the daemon starts as a transient systemd user service of its own
([Live-Upgrades.md § Who starts the runner](Live-Upgrades.md#who-starts-the-runner)) cannot inherit a
descriptor from the daemon either, so the daemon serves it the values the same way, once, on that
socket, whose address it hands the runner in the runner's environment file; the values themselves are
never in the file or the unit's properties. _Amendment (Agent Session Supervision M4, 2026-12-03),
approved by the operator on 2026-12-03: it extends the one-hop socket to a second hop, whose window lasts until the
runner unit has started._
Environment-based unlock is unchanged for a person running
`ah agent start`. Not available on Windows, where a launch needing these values refuses at the
unlock or the entitlement check.

The secret shield's variables (`AH_SHIELD_SECRET`, the values to mask; `AH_SHIELD_FROM`, the files
they are read from; `AH_SHIELD_ENV`, the variables that hold them) are removed from every process the
server starts, like its own secrets, and handed only to a launch that shields secrets
(`AH_SECRET_SHIELD_MODE` `on` or `strict`, which stays in the environment): `--print-launch-secret-needs`
answers `shield`, and the values go on the same one-shot descriptor as the passphrase and the token.
Before 2026-11-17 they stayed in the server's environment for `ah`, so every child inherited them: the
plugin host, the server's Git and the tools it runs, found by an end-to-end dispatch test's exec trace. A person running `ah agent start` with them in their
own environment is unchanged: `ah` reads its environment first, then what it was handed. A launch that
runs itself again (in a control group of its own, in the view of its branch, or on the next account)
hands the second run everything it was handed and the shield's variables it took out of its own
environment, on a descriptor of the same kind and never in the second run's environment.

Left to the child by name, because `ah` needs it and it opens nothing of the server's:
`AH_CHAT_HISTORY_KEY_FILE` (a path: `ah` hides it from the sandbox). However the shield's values reach
`ah agent start`, it hands them to the capture proxy in a 0600 file, in a directory only this user can enter, which the proxy reads once and removes (`--shield-secrets-file`), never on its command line, and removes them from its own environment before the agent
runs, so the agent's environment holds none. The file does not outlive the launch: a proxy that cannot remove it
refuses to start, naming the file; a proxy whose command line does not parse removes a file `ah` wrote (one in an
`ah-shield-*` directory) before it exits; and `ah` removes it, with its directory, when the launch fails before the
proxy took it (a later launch step fails, the proxy cannot be started, or it exits first).

Every other `AH_*` name the rule removes and a reader in the sources:

| Name                                                                                                                                             | Read by                        | Launched by a server?                                                   | Decision                                                                |
| ------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------ | ----------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| `AH_VAULT_PASSPHRASE`, `_FILE`                                                                                                                   | vault unlock                   | yes, `ah agent start`                                                   | handed over when needed; other readers are `ah credentials`, `ah login` |
| `AH_PLATFORM_TOKEN`                                                                                                                              | entitlement check              | yes, `ah agent start`                                                   | handed over when needed; the other reader is `ah credentials`           |
| `AH_SHIELD_SECRET`, `AH_SHIELD_FROM`, `AH_SHIELD_ENV`                                                                                            | the capture proxy's flags      | yes, `ah agent start`                                                   | handed over when the launch shields secrets                             |
| `AH_API_KEY`, `AH_JWT`, `AH_BEARER`                                                                                                              | `ah acp` client, TUI dashboard | no                                                                      | scrubbed                                                                |
| `AH_CHROME_SAFE_STORAGE_PASSWORD`                                                                                                                | browser import, macOS only     | no: `ah credentials`, `ah browser-profiles`                             | scrubbed; the keychain still answers                                    |
| `AH_EXECUTOR_BOOTSTRAP_TOKEN`                                                                                                                    | `ah enroll`                    | no                                                                      | scrubbed                                                                |
| `AH_FLEET_CONNECT_TOKEN`, `_FILE`, `AH_GATEWAY_DATABASE_URL`                                                                                     | `ah agent access-point`        | no                                                                      | scrubbed                                                                |
| `AH_JWT_SECRET`, `AH_SAFETY_DESCRIPTOR_KEY`, `AH_PLATFORM_BOT_TOKEN`, `_FILE`, `AH_TOKEN_ENCRYPTION_KEY_PATH`, `AH_REST_TOKEN`, `AH_REST_BEARER` | `ah server`, the daemon        | a daemon `ah` auto-starts, which holds none of the server's, by intent  | scrubbed                                                                |
| `AH_LOGIN_PASSWORD`, `AH_SERVICE_SECRET`, `AH_TOTP_SECRET`, `AH_VAULT_RECOVERY_KEY`                                                              | `ah credentials`, `ah login`   | no                                                                      | scrubbed                                                                |
| `AH_PROVISION_PASSWORD`                                                                                                                          | `ah-vm-provision`              | no                                                                      | scrubbed                                                                |
| `AH_REMOTE_PASSWORD`                                                                                                                             | `ah task`                      | no                                                                      | scrubbed                                                                |
| `AH_SNAPSHOT_CLEANUP_TOKEN`                                                                                                                      | `ah agent fs` under an agent   | set explicitly by the sandbox launcher; cleanup takes `--cleanup-token` | scrubbed from what the server's environment could hold                  |
| `AH_LAUNCH_SECRETS_FD`, `_SOCKET`                                                                                                                | every `ah`                     | set explicitly for one launch                                           | scrubbed otherwise                                                      |
| Other `AH_*` server names: the signing, inbound-mail and `*_DATABASE_URL` keys                                                                   | `ah server`                    | no                                                                      | scrubbed                                                                |
