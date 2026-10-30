# Remote LLM Proxy: Device Authentication and CA Trust

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: how devices authenticate to the proxy, how they
> obtain and verify its CA, and how proxy CAs are trusted and their keys
> kept.

## Device authentication

The proxy injects real credentials, so an unauthenticated proxy would be an
open relay for the user's accounts. Every request must carry a **device proxy
token**:

- Issued by the Agent Harbor server to an enrolled device (`ah servers` /
  `ah login`). Scoped to the proxy, revocable per device.
- Sent as `Proxy-Authorization` for `CONNECT`, or as a header in base-URL mode.
- The proxy rejects missing, expired or revoked tokens before any upstream
  connection.

**One token per device (decision Q28).** A device holds one device proxy
token per vouching server, in its **device token store**
(`$XDG_STATE_HOME/agent-harbor/llm-proxy/<server>/device-token.json`, mode
`0600`, see [Configuration.md § `[llm-proxy]`](Configuration.md#llm-proxy-section)).
`ah servers proxy register` issues the device's token into that store, and
every launch in remote mode reads it from there:

- A launch that finds a token for this server and device uses it and issues
  nothing.
- A launch that finds no token registers the device itself, with the same
  request and into the same store, so a device that never ran `register`
  still ends up with exactly one token. A token the store records as expired
  (or within five minutes of expiry) is renewed the same way.
- A token the proxy refuses (revoked with `ah servers proxy tokens revoke`, or
  expired early on the server) fails the launch with a diagnostic that names
  the token id and `ah servers proxy register`. It is **not** replaced
  automatically: an automatic replacement would make revoking a token
  meaningless, because the next launch would mint a new one over the same
  user session. The refused token stays in the store, so every later launch
  fails the same way until the operator registers again (or, for a revoked
  device, until the device is allowed again and registered).
- `register` replaces the stored token and revokes the token it replaces, so
  re-registering never leaves a second active token behind.

**Device tokens never cross a network in plain HTTP (decision Q29).** The
token issue response carries the token value. `ah` refuses to request a
device token (`register`, a launch's own registration) or a proxy service
token (`service-token mint`) from a server URL that is plain `http://` to a
host other than a loopback host (`localhost`, `127.0.0.0/8`, `::1`). The
server refuses to issue either kind to a request that reached it in plain
HTTP from a non-loopback peer address (`403` `llm_proxy_plain_http_refused`;
the server itself never terminates TLS, so a request from a non-loopback
peer crossed a network without it; a front end on the same host that
reports `X-Forwarded-Proto: http` for a non-loopback client counts the same
way). Both refusals can be lifted for a network the operator trusts to
protect the traffic (a WireGuard or similar overlay) with one setting on each
side, `llm-proxy.allow-plain-http = true`: in the device's configuration, and
in the server's configuration (`ah-rest-server --config`, or for `ah server
start` its system or user configuration file; see
[Configuration.md § `[llm-proxy]` Section (server)](Configuration.md#llm-proxy-section-server)). The proxy's own
introspection client keeps its stricter rule (`https://`, or `http://` to a
loopback host, with no override), because it sends the service token and a
device token in every request.

## Certificate distribution

The proxy publishes its CA **certificate** (never the key):

```text
GET /.well-known/agent-harbor/proxy-ca.pem     -> PEM certificate
GET /.well-known/agent-harbor/proxy-ca.json    -> { sha256, not_after, name_constraints, rotated_at }
```

Devices fetch the certificate from the proxy and verify it against the
fingerprint the Agent Harbor server reports for that proxy. The server reports
it in an authenticated API response, over the device's existing server session.
The fingerprint may also be pinned in configuration. A mismatch fails closed.
Devices cache the verified certificate under Agent Harbor's state directory.
Before each launch, a device fetches it again it when the cache is older than its
`rotated_at` or the fingerprint changed.

**Which name constraints a device accepts (decision Q30).** A proxy may be
reachable under several public names (`serve-remote --public-name` repeated:
a LAN name, an overlay name, an address), and its CA permits all of them. A
device accepts the CA when, beyond the fingerprint check:

- it is a CA with a critical name-constraints extension that permits at least
  one DNS subtree and no subtree of another kind;
- the host of the configured proxy URL is permitted: a DNS host equal to (or
  under) a permitted DNS subtree, an IP host as a single-address permitted
  iPAddress subtree;
- every other permitted DNS subtree is an intercepted provider host (or a
  name under one) or a public name the server's report declares
  (`name_constraints.permitted_dns`), and has at least two labels (or is
  `localhost`): a one-label subtree such as `internal` or `lan` would cover a
  whole namespace;
- no permitted DNS subtree other than an intercepted host is a parent domain
  of one (`openai.com` above `auth.openai.com`): it would cover the
  provider's other hosts, which the proxy never intercepts;
- every permitted iPAddress subtree is a single address that is the URL's IP
  host or that the report declares (`name_constraints.permitted_ip`);
- each address family is either excluded as a whole (`0.0.0.0/0`, `::/0`) or
  restricted to such single addresses.

_Rationale._ The name constraint protects devices against a **leaked CA
key**: whoever holds it can impersonate exactly the permitted names to the
agents that trust the CA. The proxy's own public names are names of the
proxy, which a leaked key can already impersonate under the URL host; adding
the proxy's other names adds no host outside the operator's own service. The
names a device accepts are the ones the server reports for the proxy (and
`ah servers proxy status` shows to the operator), never ones only the served
certificate claims, so a proxy cannot widen the set without that showing at
the server. IP subtrees stay single addresses, because a subnet would cover
other machines. A server that reported an unrelated name (another
service's domain) would widen what a leaked key impersonates to that name;
this is accepted because the server is already trusted to vouch for the CA
itself, the agent's traffic to non-intercepted hosts never passes through the
proxy (the relay tunnels it from the device), so exploiting the name also
needs a position on the device's network path, and a provider's own domain,
the valuable target, is refused as above. The relay (`raw-tls-mitm-launch --remote-proxy`), which
receives a certificate `ah` already verified against the report and pins by
fingerprint, re-checks the same structure with the certificate's own extra
names as the declared ones.

## ☐ CA trust and key custody

_Serves: [RLP-AREQ2](Remote-LLM-Proxy.md#rlp-areq2-on-macos-installing-agent-harbor-makes-the-proxy-ca-trusted),
[RLP-AREQ3](Remote-LLM-Proxy.md#rlp-areq3-no-other-application-can-obtain-a-proxy-ca-private-key),
[RLP-AREQ4](Remote-LLM-Proxy.md#rlp-areq4-a-privileged-repair-command-named-by-ah-health)._

🚧 In progress: implemented as described below (2026-10-23); the macOS
tests (a throwaway keychain, never the login keychain) and the installer
hook have not run on a Mac yet, and the DMG drag-install and Nix paths have
no installer step (see § Installation hooks). Before this, `serve-remote`
kept its CA key in the owner-only file `ca-key.pem` of its `--state-dir`,
the local proxy wrote a per-session CA and its key into the launch's output
directory, and a macOS launch trusted a CA per process only, refusing the
agents that ignore that (Q11).

**The CAs.**

- **The local proxy's CA.** On macOS the local capture proxy signs with one
  persistent **device CA** instead of a CA per session, because only a
  persistent CA can be trusted once, at installation. It is name-constrained
  to the intercepted provider hosts, from the same source as the remote CA's
  list, with no public names. On other platforms the local proxy keeps its
  per-session CA and per-process trust, and the key reaches the proxy
  process without a file another process can read (as the device token
  reaches the relay).
- **The remote proxy's CA on the proxy host.** Its key moves from
  `ca-key.pem` into the OS secret store. `ca.pem` and `ca.json` stay in the
  state directory: they are public and served as today.
- **The remote proxy's CA on an enrolled device.** Only the certificate,
  verified as in [§ Certificate distribution](#certificate-distribution).
  It needs trust, not custody.

**Key custody.** A CA key is an item of the OS secret store, kept under the
policy of the chat-history master key
([Encrypted-Chat-History-Database.md § Key storage](Encrypted-Chat-History-Database.md#key-storage)),
under service `agent-harbor.llm-proxy-ca` and the CA's SHA-256 fingerprint
as the account:

- **macOS:** the login Keychain, with a trusted-application access list of
  the signed Agent Harbor binaries that sign with the key (`ah` and
  `llm-api-proxy`), so another same-user binary that asks gets a visible
  prompt. Updates of ad-hoc-signed builds are asked again, bounded as for the
  history key
  ([Keystore prompts and updates](Encrypted-Chat-History-Database.md#keystore-prompts-and-updates)).
  No key file is written.
- **Linux:** the Secret Service (`keyring_core`,
  `dbus-secret-service-keyring-store`). An owner-only file is used only when
  no Secret Service exists (connecting fails, as on a headless proxy host),
  with a warning that any process of the user can read it, which `ah health`
  repeats. The Secret Service does not bind an item to an application; the
  separate-uid broker of
  [Sensitive-Store-Key-Custody.md § Local custody](Sensitive-Store-Key-Custody.md#local-custody-per-os-app-binding)
  is the way to close that gap.
- **A headless Linux proxy host** (Q62): the remote proxy's key is an
  encrypted **systemd credential** of a `serve-remote` system unit that runs
  under a dedicated user, and the proxy reads it from the unit's credentials
  directory; see [§ A headless Linux proxy host](#a-headless-linux-proxy-host).
  The credential takes precedence over the OS store and `ca-key.pem`.
- **A key still in a file** (`ca-key.pem` of an earlier installation, on any
  platform where the store is available): `serve-remote` keeps using it and
  logs a warning naming `ah health fix-proxy-trust`. Nothing moves or deletes
  it except that command, after the operator confirms (RLP-AREQ4).
- **Rotation:** `serve-remote rotate-ca` stores the new key in the store
  before it writes `ca.pem` and `ca.json`, and removes the old item after
  the switch.
- **Name constraints** are unchanged: no CA without a critical
  name-constraints extension is created, trusted or accepted.

**Trust on macOS.**

- **At installation.** The installer's step creates the device CA (key
  straight into the Keychain) and trusts its certificate as a root for SSL
  only, in the admin trust settings, with the certificate in the user's
  login keychain (`security add-trusted-cert -d -r trustRoot -p ssl -k
<login keychain>`, run as the user; decision Q107,
  [§ Trusting a CA without root](#trusting-a-ca-without-root)). On a device that is already enrolled with
  `[llm-proxy]` configured, it also trusts the remote proxy's CA, after
  verifying it against the server's fingerprint report. A device enrolled
  later, or a remote CA rotated since, is brought up to date by the repair
  command.
- **Agent Harbor tracks what it trusted:** the fingerprints of the CAs it
  added are recorded in its state directory, so the repair command removes
  the trust of a CA it added that is no longer current (a rotated remote CA,
  a replaced device CA) and never touches a certificate it did not add.
- **A launch never changes trust settings.** It keeps the per-process trust
  injection for every agent. For an agent that verifies only against the
  system trust settings (Go agents such as `agy`, Q11), it checks that the
  CA the agent will see is trusted; when it is not, the launch fails with a
  diagnostic naming `ah health fix-proxy-trust`, instead of the refusal of
  Q11.
- **Linux** trust settings are never changed: per-process trust serves the
  agents there (RLP-AREQ2 is a macOS requirement).

**What `ah health` checks.** A **proxy trust** section, one entry per CA:
the local device CA; the remote CA of the configured `[llm-proxy]` server;
and, with `--proxy-state-dir`, the CA of a `serve-remote` state directory on
this host. Each entry reports whether the CA is name-constrained, where its
key is (OS store, systemd credential, file, missing; devices hold no remote
key), and on macOS
whether it is trusted for SSL, plus any stale CA Agent Harbor trusted. A
failing entry makes the section a warning and names
`ah health fix-proxy-trust`. A remote CA is stale only on a valid server
CA report naming another CA; while the report is unavailable its trust is
kept and never offered for removal
([§ The server's CA report is unavailable](#the-servers-ca-report-is-unavailable),
Q105).

**The repair command.** `ah health fix-proxy-trust`
([CLI/repo.md](CLI/repo.md#ah-health-fix-proxy-trust)) makes those checks
pass. For each failing check it prints what it will change and why, asks,
and only then changes it:

1. creates a missing device CA, with its key straight into the OS store;
2. moves a key stored in a file into the OS store, reads it back and
   compares it, and then asks separately before deleting the file. A
   declined deletion keeps the file and is reported as still failing. On a
   headless Linux host, which has no OS store, it explains how to keep the
   serve-remote key as a systemd credential instead, and deletes the file
   only when it reads the credential itself and it holds the key
   ([§ A headless Linux proxy host](#a-headless-linux-proxy-host));
3. on macOS, trusts each current CA and removes the trust of the stale ones
   Agent Harbor added. These changes need an administrator's authorization
   that macOS presents in its own dialog on the Mac's screen, even to root.
   The repair runs `security` as the user, from its own process, so that
   macOS shows that dialog to the user at the screen; nothing runs as root
   (🚧 decision Q107, unverified on a Mac;
   [§ Trusting a CA without root](#trusting-a-ca-without-root)). A session
   that cannot answer the authorization gets no change and a message naming
   the Mac's screen and Screen Sharing
   ([§ A session that cannot answer the authorization prompt](#a-session-that-cannot-answer-the-authorization-prompt)).

A run that leaves a check failing, or in which a change failed or was
declined, exits `1`: a repair that did not repair never reports success to
a script or a rollout.

It never trusts a CA that lacks the name constraints or whose fingerprint
differs from the server's report, and it never turns off certificate
verification.

**Details fixed by the implementation.**

- **Where things are.** The device CA is `ca.pem` and `ca.json` in
  `$XDG_STATE_HOME/agent-harbor/llm-proxy/device-ca/` (the LLM proxy state
  directory of [§ Device authentication](#device-authentication)), common
  name `Agent Harbor Local LLM Proxy CA`, constrained exactly like a remote
  CA with no public names. The record of the CAs Agent Harbor trusted is
  `trusted-cas.json` in the same state directory (role, fingerprint,
  certificate, time; owner-only).
- **Who may read a key on macOS.** The Keychain item is created with an
  explicit trusted-application access list (`SecAccessCreate`): the running
  binary and its sibling (`ah` and `llm-api-proxy`, found next to each other,
  on `PATH` or through `AH_LLM_API_PROXY_BIN`). The access list is read back
  for `ah health`; one that lets any application read the key, or that names
  other binaries (an earlier installation's paths), is a failing check, which
  the repair fixes by storing the key again (action `restrict-key-access`;
  macOS may first ask to release the old item).
- **The local proxy.** `ah` passes `--device-ca-dir` to `raw-tls-mitm-launch`
  on macOS when the device CA exists. The proxy reads the key with the
  Keychain's dialogs off (a launch shows no prompt) and signs with the device
  CA when it loads and permits every routed host; otherwise it warns, names
  the repair command and uses a per-session CA. On every platform the
  listener keeps its CA key in memory and writes only `ca.pem` to the
  launch's output directory.
- **`serve-remote`.** Always applies the custody above; it has no option
  to keep the key in a file. The only file fallback is the automatic one of
  a Linux host without a Secret Service (a warning at every start, reported
  by `ah health --proxy-state-dir`); macOS never falls back. A rotation with
  the OS store also removes the replaced CA's `ca-key.pem`, the key of a CA
  no longer served.
- **Tests.** A test never touches the login Keychain or the Secret Service
  of the host it runs on. The custody logic is tested against an in-memory
  store, the macOS Keychain calls against a throwaway keychain file created
  for the test, and the trust and repair logic against fakes. A test that
  runs the `serve-remote` binary sets `AH_TEST_PROXY_CA_KEY_IN_FILE=1`, which
  keeps the key in `ca-key.pem`; only a debug build reads that variable, so
  a release build cannot be told to keep a CA key in a file. No test starts
  or changes a systemd unit: the credentials directory is a temporary
  directory laid out as the service manager lays it out, and the test that
  uses the real `systemd-creds` encrypts in its unprivileged user-scoped mode
  with the host key only (`--user --with-key=host`). That changes nothing
  on the host only while the host key `/var/lib/systemd/credential.secret`
  exists (the credential service creates a missing one, and the TPM2 path
  may provision a key in the TPM), so the test runs only where the host key
  exists or when `AH_TEST_REQUIRE_SYSTEMD_CREDS=1` asks for it; otherwise it
  is a recorded skip, and with that variable a missing or failing
  `systemd-creds` is a failure.
- **Linux builds** (Q52). The promised Linux secret store is the **Secret
  Service** (the freedesktop.org D-Bus API, as provided by GNOME Keyring or
  KWallet), reached only by a build that links it (`ah`'s
  `vault-os-keychain` feature, `ah-vault`'s `os-keychain-native`, as for the
  chat-history key and the vault's `os-keychain` unlock). The Nix packages
  for Linux (`ah-binary`, `ah-binary-unwrapped` in `nix/packages.nix`) build
  `ah` and `llm-api-proxy` with it; the static musl builds (`ah-musl`,
  `llm-api-proxy-musl`) and a plain `cargo build` do not. A build without it
  behaves as a host without a Secret Service.
- **The fallback, as it stands.** Where the Secret Service cannot be used
  (a build without it, no session bus, no Secret Service on the bus, as on a
  headless proxy host without a keyring daemon), `serve-remote` keeps the
  CA key in `ca-key.pem` in its state directory (mode `0600`, owner-only),
  warns at every start, and `ah health --proxy-state-dir <DIR>` reports the
  entry with `key_storage: file` and the cause in its problem text (the
  store's own reason: "this build does not link a native OS keystore …" or
  the D-Bus connection error), so a build without the store is told apart
  from a host without one. With the file, RLP-AREQ3 does not hold (any
  process of the user can read it); the problem text names the systemd
  credential, the way a headless Linux proxy host meets RLP-AREQ3 (Q62,
  [§ A headless Linux proxy host](#a-headless-linux-proxy-host)). The file
  stays the documented fallback: a host may keep it, and `ah health` keeps
  reporting it.
- **Launch check.** A remote-mode launch of `agy` on macOS reads the system
  trust of the verified remote CA (admin, then user trust domain) after the
  CA is verified and before the agent starts, and fails naming
  `ah health fix-proxy-trust` unless it is trusted for SSL.

### A session that cannot answer the authorization prompt

_Decision Q102 (2026-10-29)._ 🚧 Implemented, unverified on a Mac. Decision
Q107 replaced the mechanism that obtained administrator rights (see "The
replaced mechanism" below and
[§ Trusting a CA without root](#trusting-a-ca-without-root)).

Fleet hosts are usually reached over SSH. An operator once ran
`ah health fix-proxy-trust` on a fleet Mac from a terminal attached over
SSH, with nobody at the Mac's screen. Neither CA became trusted, yet the
operator saw exit status `0` beside a `Proxy trust: WARNING` summary.

**macOS requires an interactive authorization.** Since macOS 11 a change
of the admin trust settings (`SecTrustSettingsSetTrustSettings`, which
`security add-trusted-cert -d` and `remove-trusted-cert -d` call) needs an
interactive authorization even when it runs as root. Where it cannot be
shown, the call fails with "The authorization was denied since no user
interaction was possible" (`errAuthorizationInteractionNotAllowed`,
`-60007`). See
[Apple Developer Forums 686068](https://developer.apple.com/forums/thread/686068)
and [671582](https://developer.apple.com/forums/thread/671582). `sudo`
over SSH with nobody at the Mac's screen therefore cannot make the change.
The repair names no non-interactive alternative. The workarounds reported
elsewhere are a configuration profile pushed by MDM, which this spec does
not cover, and loosening the `com.apple.trust-settings.admin`
authorization right, which weakens the host and is reported not to work on
recent releases.

**The replaced mechanism.** Until decision Q107 the repair selected the
elevation by session: in a graphical (Aqua) session that is not an SSH
session it ran `security` as root through the macOS authorization prompt
(`osascript`, `do shell script … with administrator privileges`).
Otherwise it ran `security` through `sudo`, which asks for the password on
the terminal. Fleet evidence showed that the `osascript` path is not a
working path. On
one fleet Mac it failed on every attempt with the operator at the Mac's
screen:
`execution error: SecTrustSettingsSetTrustSettings: The authorization was
denied since no user interaction was possible. (1)`, the `-60007` failure.
The root context of `do shell script` evidently cannot present the second
authorization that macOS requires for the admin trust settings. On another
Mac the same path succeeded. On the failing Mac, `sudo security
add-trusted-cert -d -r trustRoot -p ssl -k
/Library/Keychains/System.keychain` from a terminal in the graphical
session at the screen (iTerm2) did trust the CAs. The replacement
authorizes interactively in the user's graphical session: `ah` runs
`security` as the user, from its own process in the user's terminal, so
that macOS shows its own trust-settings dialog
([§ Trusting a CA without root](#trusting-a-ca-without-root)).

**What the repair reads before a trust change.** These are signals, not
proof, and one that cannot be read never blocks a change. A probe that runs
a command (`launchctl`, `tmux`) gets three seconds and is otherwise killed
and treated as unread. The `tmux` client reaches only the server `$TMUX`
names:

| Signal                                             | Source                                                                                                                                                                                                                             |
| -------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| The process is in a graphical (Aqua) login session | `launchctl managername` answers `Aqua` (`man launchctl`)                                                                                                                                                                           |
| The user at the Mac's screen                       | the owner of `/dev/console`, which `SCDynamicStoreCopyConsoleUser` also reports ([docs](https://developer.apple.com/documentation/systemconfiguration/1517123-scdynamicstorecopyconsoleuser)); `root` while the login window shows |
| The user the command acts for                      | the real uid, or `SUDO_UID` under `sudo`                                                                                                                                                                                           |
| An SSH terminal                                    | `SSH_CONNECTION`, `SSH_CLIENT` or `SSH_TTY`                                                                                                                                                                                        |
| A tmux session last attached over SSH              | `tmux show-environment SSH_CONNECTION` (tmux's `update-environment`)                                                                                                                                                               |

- **Refused up front:** when the process is outside every graphical login
  session, the login window is on the screen, or another user is at it.
  Then no trust change is asked about or attempted, and the remote CA is
  not fetched. Each change is `failed` with `reason: needs-console-user`.
  The message is printed before the changes and again as the last line.
  It says that the trust settings change only after an administrator
  authorization is approved on the Mac's own screen, and gives the reason.
  It says to run `ah health fix-proxy-trust` again from a terminal on the
  Mac itself, at its screen or over Screen Sharing, as this user. It also
  says that `sudo` over SSH while nobody is at the screen does not help.
- **Attempted, with a notice:** when the session looks remote (an SSH
  terminal or a tmux session attached over SSH) but stays in this user's
  graphical session while this user is at the screen. Someone may be
  there. Before the first change the notice says that the authorization
  appears on the Mac's own screen and that the changes fail if nobody can
  answer it.
- **After a failed change** the error decides the cause, and the session
  only chooses the wording. `security` prints the Security framework's
  message without its code (`cssmPerror`), so the message decides when no
  code ends the output. The messages are the comments of
  [`Authorization.h`](https://github.com/apple-oss-distributions/Security/blob/main/OSX/libsecurity_authorization/lib/Authorization.h)
  and [`SecBase.h`](https://github.com/apple-oss-distributions/Security/blob/main/base/SecBase.h):

| Code and `security`'s message                                                                                                                                       | Cause                                    | `reason`                                                                                |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------- | --------------------------------------------------------------------------------------- |
| `-60007` `errAuthorizationInteractionNotAllowed` ("… no user interaction was possible"), `-25308` `errSecInteractionNotAllowed` ("User interaction is not allowed") | the authorization could not be presented | `interaction-not-possible` (see below)                                                  |
| `-60006` `errAuthorizationCanceled` ("… canceled by the user")                                                                                                      | cancelled                                | `authorization-canceled` (and when the session looks remote, where the dialog appeared) |
| `-60005` `errAuthorizationDenied` ("The authorization was denied."), `-25293` `errSecAuthFailed` ("… passphrase you entered is not correct")                        | not an administrator                     | `authorization-denied`                                                                  |
| other                                                                                                                                                               | `security`'s own output                  | none                                                                                    |

`interaction-not-possible` does not claim that nobody was at the screen:
the replaced mechanism produced it with the operator there. The message
says that the `security` call could not present the macOS trust-settings
authorization, and that nothing was changed. When the session is in the
graphical session of the user at the screen, with no SSH or
tmux-over-SSH signal, the message says that an absent user is not the
cause, and to run `ah health fix-proxy-trust` from a new window of a
terminal app on the Mac itself, without `sudo` and outside tmux or
screen: a multiplexer server started outside the graphical session hands
its shells that server's session, which cannot show the dialog
(decision Q107). Otherwise it says that the failure happens when nobody
is at the screen, giving the session's reason when there is one, and to
run the command without `sudo` from a terminal on the Mac itself, at its
screen or over Screen Sharing.

**Exit status.** A run exits `1` when a check still fails, and also when a
change failed or was declined, even if the checks read afterwards pass.
`Proxy trust: WARNING` and exit `1` always go together. The scheme needs
no new exit code: the JSON `reason` tells a Mac that needs someone at its
screen, or whose authorization could not be presented, from one that
failed otherwise.

Which code path produced the reported exit `0` is not established. The
command's code derives the exit status and the summary from the same
checks, at the release pin and now. `std::process::exit` carries that
status out of every branch, `--json` and `--yes` included. The macOS
app's `ah-launcher` `exec`s `ah`, so it passes the status through. One
path does report success over a failed step: the Homebrew cask's
`postflight` runs `fix-proxy-trust --yes` with `must_succeed: false`, so
`brew install` or `brew upgrade` exits `0` after printing the summary. That
is by design ([§ Installation hooks](#installation-hooks)), and it is not
known to be what the operator ran. The fix is that every outcome
described here exits `1`, together with tests of the exit status through
the real binary.

**Tests.** The session assessment, the diagnosis and the exit status are
pure functions, tested on every host. The repair is tested against a fake
trust store and a scripted session. The command lines of the trust
changes (decision Q107) are tested through `SecurityCli` with a runner
that records each argv. The real `ah` is tested through a
debug-build-only seam, `AH_TEST_PROXY_TRUST_FAKE_MACOS`, which names a
script of the session and of `security`'s failure. It replaces the host's
context with a macOS-shaped one made of an in-memory key store and a
scripted `security` tool that answers the real mechanism's commands from
in-memory trust settings and logs each argv, so the test also checks the
command lines through the real binary. A release build does not contain
the seam. The probe of a real Mac's session, and the read-only
`security login-keychain`, run only on macOS.

### Trusting a CA without root

_Decision Q107 (2026-10-29)._ 🚧 Implemented, unverified on a Mac: the
command lines, the diagnosis and the repair are tested on Linux, the
macOS code is not compiled here, and the operator's run below is pending.
What is verified is what Apple's published source and the reports cited
here say.

**Research.**

- **What `security` does.** `security add-trusted-cert` adds the
  certificate to the keychain `-k` names, and to no keychain without `-k`.
  It then calls `SecTrustSettingsSetTrustSettings` in the domain chosen
  by `-d` (admin) or its absence (user).
  `remove-trusted-cert [-d]` calls `SecTrustSettingsRemoveTrustSettings`
  in the same domain and leaves the certificate where it is
  ([`trusted_cert_add.c`](https://github.com/apple-oss-distributions/Security/blob/main/SecurityTool/macOS/trusted_cert_add.c)).
- **How a trust settings change is authorized.** Before writing, the call
  asks Authorization Services for the right `com.apple.trust-settings.admin`
  (or `com.apple.trust-settings.user` for the user domain), with
  interaction allowed, in the calling process, "so prompt occurs in
  caller's UI context". Root is exempt only while System Integrity
  Protection is disabled (`TrustSettings::flushToDisk` and
  `canAddTrustSettingsAsRoot` in
  [`TrustSettings.cpp`](https://github.com/apple-oss-distributions/Security/blob/main/OSX/libsecurity_keychain/lib/TrustSettings.cpp)).
  The admin right's rule is `authenticate-admin`: an administrator's name
  and password. The user right's rule is the session owner's own password
  ([`authorization.plist`](https://github.com/apple-oss-distributions/Security/blob/main/OSX/authd/authorization.plist)).
  Running as root therefore adds nothing to the trust settings change
  ("Running as the root user alone is no longer sufficient to modify
  certificate trust", macOS 11 release notes, quoted in
  [FiloSottile/mkcert#415](https://github.com/FiloSottile/mkcert/issues/415)).
  Apple DTS calls the GUI and MDM the two supported ways to install a
  trusted root
  ([Apple Developer Forums 786974](https://developer.apple.com/forums/thread/786974)),
  and Apple's engineers expect a real user to approve every trust change
  ([686068](https://developer.apple.com/forums/thread/686068)).
- **Where the dialog appears.** A process of the user's graphical (Aqua)
  login session gets macOS's authorization dialog: a shell in Terminal or
  iTerm2 at the screen, with or without `sudo`. On the fleet Mac, `sudo
security add-trusted-cert` there worked. A script run by AppleScript's
  `do shell script … with administrator privileges` did not get the dialog
  on that Mac. The same failure is reported for AppleScript-run scripts
  elsewhere
  ([arduino/arduino-create-agent#637](https://github.com/arduino/arduino-create-agent/issues/637);
  Apple DTS on the `security` tool in such contexts,
  [Apple Developer Forums 671582](https://developer.apple.com/forums/thread/671582)).
  An SSH login is outside the graphical session and gets no dialog.
- **Where root is needed.** Writing `/Library/Keychains/System.keychain`
  needs root (`errSecWrPerm`;
  [Apple Developer Forums 769573](https://developer.apple.com/forums/thread/769573);
  the `osascript` failure "SecCertificateAddToKeychain: Write permissions
  error" in arduino-create-agent#637). mkcert keeps the System keychain and
  runs `security add-trusted-cert -d -k /Library/Keychains/System.keychain`
  and `remove-trusted-cert -d` through `sudo`
  ([`truststore_darwin.go`](https://github.com/FiloSottile/mkcert/blob/master/truststore_darwin.go)).
  Since macOS 11 that `sudo` only buys the keychain write.
- **The user domain.** It needs only the session owner's password, so a
  user who is not an administrator could trust a CA for themselves. The
  user's own processes honour it: Go's verifier on macOS calls
  `SecTrustEvaluateWithError`, which reads the admin and user trust
  settings. Other users and root daemons do not. RLP-AREQ2 asks for the
  agents `ah` launches, which run as the user, and the launch check of
  `agy` already accepts either domain. The device CA is per user (its key
  is in that user's login keychain), so user-domain trust would be the
  tighter scope. It is not chosen here, because the admin domain is what
  the specs and the fleet Macs already use, and what the operator verified
  by hand. Switching domains is an operator question (see Open questions).

**The mechanism.** `ah` runs `/usr/bin/security` as the user it runs as,
from its own process, with each word one argument and no shell, and with
stdin `/dev/null`: the authorization is macOS's own dialog, never the
terminal. The CA stays in the admin domain. The certificate goes into the
user's login keychain, so no step needs root. That this makes the CA an
anchor for the user's processes is **inferred from Apple's source, not
documented**: trustd looks for a certificate's issuer in the user's
keychain search list (`kSecLegacyCertificateSource`,
`SecItemCopyParentCertificates_osx`), and recognizes a found issuer as an
anchor when its hash has an admin or user trust setting
(`SecLegacyAnchorSourceContains`, `SecTrustSettingsUserAdminDomainsContain`)
([`SecCertificateSource.c`](https://github.com/apple-oss-distributions/Security/blob/main/trust/trustd/SecCertificateSource.c),
[`SecTrustServer.c`](https://github.com/apple-oss-distributions/Security/blob/main/trust/trustd/SecTrustServer.c),
[`SecItem.cpp`](https://github.com/apple-oss-distributions/Security/blob/main/OSX/libsecurity_keychain/lib/SecItem.cpp)).
The admin domain's own list of trusted certificates
(`SecTrustSettingsCopyCertificates`, which `security dump-trust-settings
-d` prints) searches only the System keychain and the system roots, so it
does not include a CA kept in a login keychain. Apple documents only that
"any certificate which resides in a keychain can have associated with it a
set of Trust Settings"
([`SecTrustSettings.h`](https://github.com/apple-oss-distributions/Security/blob/main/trust/headers/SecTrustSettings.h)).
For the connections `ah` sets up the keychain matters less than it
seems: both proxies send their CA after the leaf (`mitm.rs` and
`remote/server.rs` in `llm-api-proxy`), so trustd takes the CA from the
presented chain, the first of its parent sources, and only the hash
lookup in the trust settings decides that it is an anchor. Step 4 of the
verification below is what tests the inference.

| Step                    | Command lines                                                                                                                                                                                                                                                                                                   |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Find the login keychain | `security login-keychain`                                                                                                                                                                                                                                                                                       |
| Trust a CA              | `security add-trusted-cert -d -r trustRoot -p ssl -k <login keychain> <ca.pem>`: macOS asks for an administrator's name and password in its dialog                                                                                                                                                              |
| Remove a stale CA       | `security remove-trusted-cert -d <ca.pem>` (same dialog; a trust setting already gone, "could not be found" or "No Trust Settings were found", counts as removed), then `security find-certificate -a -Z <login keychain>` and, when it lists the CA, `security delete-certificate -Z <SHA-1> <login keychain>` |
| Check                   | `SecTrustSettingsCopyTrustSettings`, admin then user domain (unchanged): it reads the domain the repair writes, and accepts a user-domain trust an operator added by hand                                                                                                                                       |

- **A copy in the System keychain** (an earlier version's, or one trusted
  by hand with `sudo`) is not deleted: once its trust setting is removed it
  confers nothing, and deleting it is the one step that needs root. The
  explanation of the removal names the command,
  `sudo security delete-certificate -Z <SHA-1> /Library/Keychains/System.keychain`.
- **The login keychain** is what `security login-keychain` prints, with
  its indentation and quotes removed. It is used only when it is a
  `.keychain-db` (or `.keychain`) file at an absolute path, with no `.` or
  `..` component, inside the home directory the user database gives for
  the user `ah` runs as; otherwise nothing is changed.
- **Under `sudo`** (root with `SUDO_UID`) a trust change is refused before
  `security` runs. The certificate would go into root's login keychain,
  out of reach of the user's agents, and the authorization needs no root.
- **Over SSH** with nobody at the screen the change is still refused up
  front with `needs-console-user`
  ([§ A session that cannot answer the authorization prompt](#a-session-that-cannot-answer-the-authorization-prompt)).
- **Exit status and `reason`** are unchanged: `needs-console-user`,
  `interaction-not-possible`, `authorization-canceled` and
  `authorization-denied` all still apply. AppleScript's `-128` no longer
  occurs.

**Verifying on a Mac.** The operator runs this at the Mac's own screen, in
a new Terminal or iTerm2 window, as the user the agents run as, outside
tmux. Each step names what it must show.

1. **Undo the trust added by hand with `sudo`.** Note each CA's `sha256`
   from `ah health --json` (its `proxy_trust` entries). Export the proxy CAs
   from the System keychain (both common names end in "LLM Proxy CA") and
   print their fingerprints:

   ```sh
   cd "$(mktemp -d)"
   security find-certificate -a -c "LLM Proxy CA" -p /Library/Keychains/System.keychain \
     | awk '/BEGIN CERTIFICATE/ { n++ } { print > ("ca-" n ".pem") }'
   for CA in ca-*.pem; do
     echo "$CA $(openssl x509 -in "$CA" -noout -fingerprint -sha256 | cut -d= -f2 | tr -d : | tr A-F a-f)"
   done
   ```

   For each `CA` file whose fingerprint is one of those `sha256` values:

   ```sh
   SHA1=$(openssl x509 -in "$CA" -noout -fingerprint -sha1 | cut -d= -f2 | tr -d :)
   security remove-trusted-cert -d "$CA"
   sudo security delete-certificate -Z "$SHA1" /Library/Keychains/System.keychain
   ```

   `remove-trusted-cert` runs without `sudo`, and macOS shows its
   trust-settings dialog for it: approving it is already a first check of
   the new mechanism. Only the System keychain deletion needs `sudo`.
   Afterwards `ah health` must report each CA as not trusted
   (`Proxy trust: WARNING`), and `security dump-trust-settings -d` must no
   longer list "LLM Proxy CA".

2. **Repair.** Run `ah health fix-proxy-trust` (no `sudo`), and answer
   `y` to each trust question. For each CA macOS shows its own dialog, "You
   are making changes to the System Certificate Trust Settings", asking for
   an administrator's name and password. Approve it. The command must
   print `Done.` for each trust change, end with `Proxy trust: OK`, and
   `echo $?` must print `0`. With each CA's `SHA1` from step 1, the CA must
   be in the login keychain and not in the System keychain:

   ```sh
   LOGIN_KC=$(security login-keychain | sed -e 's/^[[:space:]]*"//' -e 's/"[[:space:]]*$//')
   security find-certificate -a -Z "$LOGIN_KC" | grep -i "SHA-1 hash: $SHA1"
   security find-certificate -a -Z /Library/Keychains/System.keychain | grep -i "SHA-1 hash: $SHA1"
   ```

   The first `grep` must print one line, the second nothing.
   `security dump-trust-settings -d` does **not** list these CAs, and that
   is expected: it enumerates the admin domain's certificates only from the
   System keychain and the system roots (`SecTrustSettingsCopyCertificates`
   in
   [`SecTrustSettings.cpp`](https://github.com/apple-oss-distributions/Security/blob/main/OSX/libsecurity_keychain/lib/SecTrustSettings.cpp)),
   while the trust setting itself is keyed by the certificate's hash. Step 3
   reads it that way.

3. **Check.** `ah health` reports `Proxy trust: OK`, and each CA in
   `ah health --json` has `"trusted": true`.
4. **A remote turn.** On an enrolled device with `[llm-proxy]` remote mode,
   `ah claude` and `ah agy` each complete one turn through the remote
   proxy (for example `ah agy -p "Say hi"`). `agy` is the Go agent that
   verifies only against the system trust settings. It must not be
   refused with "verifies TLS only against the macOS system trust
   settings", and must show no certificate error. This is the step that tests
   the inference above ("The mechanism"). If step 3 passes and this step
   fails with a certificate error, report it: the user domain (see Open
   questions) is then the fallback.
5. **Over SSH with nobody at the screen.** At the screen, remove the trust
   of one CA again with step 1's `security remove-trusted-cert -d "$CA"`
   (keep the file: `ah health fix-proxy-trust` writes its own). Then log
   out of the graphical session, or lock the screen and walk away, and
   from another machine run
   `ssh <mac> 'ah health fix-proxy-trust --yes --json; echo "exit $?"'`.
   It must print `exit 1`, and each `trust-ca` change in the JSON must have
   `"outcome": "failed"` and `"reason": "needs-console-user"`. No dialog
   appears on the Mac.
6. **Cancel.** Back at the screen, logged in, with that CA still untrusted,
   run `ah health fix-proxy-trust --yes --json; echo "exit $?"` and press
   Cancel in macOS's dialog. It must print `exit 1`, and the `trust-ca`
   change must have `"outcome": "failed"` and
   `"reason": "authorization-canceled"`. Run `ah health fix-proxy-trust`
   once more and approve, to leave the Mac trusted.

Report the macOS version, the output of each step, and any dialog text
that differs from the above. On success the 🚧 of this section and of
[§ A session that cannot answer the authorization prompt](#a-session-that-cannot-answer-the-authorization-prompt)
can be lifted.

**Open questions.**

- **Admin or user domain.** The user domain needs no administrator and
  confines the trust to the user whose agents use it. Its cost is that the
  CA is trusted only for that user, and that a user-domain trust is
  changed with the user's own password, so any program that can get the
  user to type it can add a root. The user domain is also the combination
  Apple's own code enumerates with the login keychain (the user domain's
  list searches the user's keychains, the admin domain's does not; see
  "The mechanism"), so it rests on less inference. Decide whether to
  switch.
- **MDM.** Apple's supported non-interactive path is a
  `com.apple.security.root` payload pushed by MDM. A fleet under MDM could
  trust the remote proxy's CA that way, and only the device CAs, which are
  created per user, would still need the dialog. Decide whether the fleet
  uses MDM for this.

### The server's CA report is unavailable

_Decision Q105 (2026-10-29)._ A fleet Mac's `ah health` called the remote
proxy's CA, which the proxy still served and which was still correct,
"(stale) … no longer current", and `ah health fix-proxy-trust` offered to
remove its trust because "it has been replaced". At the same time the fleet
hub answered `GET /.well-known/agent-harbor/proxy-ca.json` on its REST port
with the WebUI's page (`200 text/html`). The hub never served that
document: the proxy serves it on its own listener
([§ Certificate distribution](#certificate-distribution)), and the hub's
WebUI answered every unknown path with its SPA. Neither `ah health` nor the
repair read that document either. They called a remote CA stale whenever
it was not the CA cached on the device, so a device with no cached CA, or
whose `[llm-proxy]` server could not be resolved, called its trusted remote
CA replaced on no evidence at all.

**The server's CA report.** The authority on which remote CA is current is
the fingerprint report the server vouches for
(`GET /api/v1/llm-proxy/registration`, over the device's server session),
the same report a launch verifies the CA against. A **valid** report is a
`200` answer with a JSON media type (`application/json` or
`application/*+json`) that parses as a registration whose fingerprint is a
SHA-256 digest and agrees with a configured `ca-sha256` pin. Anything else
makes the report **unavailable**, with the reason: no answer within 20
seconds, no connection, a `404`, another non-`200` status, no or another
media type (a web page served in its place), a body that is not JSON or not
a registration, or a pin that disagrees. Messages repeat at most the
answer's media type and a bounded parse error, never its body.

**Only a valid report naming another CA makes a remote CA stale.** For each
remote CA Agent Harbor trusted earlier that is still trusted and is not the
CA the device last verified (its cache):

- `ah health fix-proxy-trust` asks the server for its report, once, and
  only when there is such a CA. A valid report naming another CA marks it
  stale, and the repair offers to remove its trust as before. A valid
  report naming it means it is current: it is not listed. An unavailable
  report leaves it as it is: it keeps its trust, is listed with
  `report_unavailable` (the reason), is never stale, and no removal is
  offered, also when the device's cache names a newer CA. With no remote
  proxy configured, or its server unresolvable, there is nothing to ask
  and the report is unavailable.
- `ah health` asks no server. The CA the device last verified against the
  server's report stands in for a valid report, so a different CA trusted
  earlier is stale. With nothing cached, or no remote proxy configured,
  the report is unavailable, with that reason.

The device keeps no copy of the report itself; the verified certificate it
caches is its record of the last valid one.

**What the operator sees, and the exit status.** The entry's line in the
**Proxy trust** section reads "Agent Harbor trusted this CA earlier;
whether it is still current is unknown: the server's CA report is
unavailable (<reason>). Its trust is kept." An unavailable report is not a
problem: the entry passes. It changes neither `ah health`'s exit status
(proxy trust never does) nor `fix-proxy-trust`'s: a run with nothing else
to fix exits `0`. The section's summary then reads
`Proxy trust: OK, but the server's CA report is unavailable (see below)`,
because `Proxy trust: WARNING` goes with exit `1` (Q102). A local or
serve-remote CA trusted earlier is judged by the device alone and is stale
whenever it is not current, as before.

A report the configured `ca-sha256` pin disagrees with is unavailable too,
so nothing is removed, but it is also a **problem** on the entry ("the
server reports the remote proxy CA <reported>, which the configured
llm-proxy ca-sha256 pin <pinned> refuses …"): the summary is
`Proxy trust: WARNING` and `fix-proxy-trust` exits `1`. A pin that
disagrees with the server means the pin is out of date or the server is
not the one the pin was taken from, and launches through the remote proxy
are refused until they agree (Q14), so it must not read as a passing
entry.

**Tests.** The classification of every answer, and the fetch over a real
connection (a valid report, the WebUI's page, a server that never answers,
one that is down, a disagreeing pin), are tested in the client. The
repair is tested against fakes for each unavailable reason and for a valid
report naming another CA or the trusted one, and for a report the pin
refuses. The real `ah` is tested
through the `AH_TEST_PROXY_TRUST_FAKE_MACOS` seam, whose script names the
certificates trusted from the start (`trusted`), against a stand-in server
that answers with a web page and one that answers with a valid report.
The hub side is
[REST-Service/API.md § Reserved paths and the WebUI fallback](REST-Service/API.md#reserved-paths-and-the-webui-fallback).

### A headless Linux proxy host

_Decision Q62 (2026-10-26)._ A proxy host that runs `serve-remote` without
anyone logged in (a server, a VM) has no unlocked Secret Service after a
reboot, so the OS-store-first policy leaves its CA key in `ca-key.pem`. The
store such a host needs must meet two requirements at once:

- **R1, no other application reads the key:** no process outside the proxy
  service, of this user or another, obtains the key.
- **R2, unattended start:** the service starts after a reboot with nobody
  present to type a password or approve a prompt.

**The candidates.**

| Store                                                        | R1 (others cannot read)                                                                                                                                            | R2 (unattended start)                                                                                                                                                                                                                   | Verdict                                                                               |
| ------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| Secret Service (GNOME Keyring), auto-unlocked by PAM, linger | No: an unlocked collection gives every item to any client on the user's session bus, with no binding to an application (KC-AREQ1)                                  | No: PAM unlocks the login keyring with the login password at an interactive login; `loginctl enable-linger` starts the user manager without it, so the keyring stays locked, and a keyring with an empty password is stored unencrypted | Rejected                                                                              |
| Kernel keyrings (`keyctl`: user, session, persistent)        | Partly: possession or user permissions, but every process of the user can search the user keyring                                                                  | No: memory only, gone at a reboot, so the key needs another store to come back from                                                                                                                                                     | Rejected                                                                              |
| TPM2 sealing done by Agent Harbor (`tpm2-tss`)               | As systemd credentials, but only if we also build the PCR policy and keep `/dev/tpmrm0` from other users (it is group `tss`)                                       | Yes                                                                                                                                                                                                                                     | Rejected: reimplements systemd's credential encryption, and only on hosts with a TPM2 |
| A dedicated system user owning `ca-key.pem` (`0600`)         | Yes against other users; root reads it                                                                                                                             | Yes                                                                                                                                                                                                                                     | Fallback (below)                                                                      |
| **systemd encrypted credential** under a dedicated user      | Yes against other users: the ciphertext needs root's host key (and the TPM2); the plaintext exists only in the unit's private credentials directory; root reads it | Yes: the service manager decrypts it at every start                                                                                                                                                                                     | **Chosen**                                                                            |

**What is chosen.** `serve-remote` runs as a **system** unit under a user
that runs nothing else: a dedicated system user (for example
`ah-llm-proxy`), or `DynamicUser=yes`. Its CA key is a systemd credential
named `agent-harbor.llm-proxy-ca-key`, encrypted with `systemd-creds
encrypt` against the host key and, where the host has a TPM2, the TPM2
(`--with-key=host+tpm2`; `--with-key=host` without one; never `tpm2` alone,
which whoever obtains the ciphertext and the TPM device can decrypt without
being root), and loaded with
`LoadCredentialEncrypted=`. At every start the service manager decrypts it,
unattended, into the unit's credentials directory
(`/run/credentials/<unit>/`, a private, read-only mount in non-swappable
memory where the kernel permits, readable only by the unit's user and
root) and exports it as
`$CREDENTIALS_DIRECTORY`
([systemd.exec(5) § Credentials](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html#Credentials),
[systemd-creds(1)](https://www.freedesktop.org/software/systemd/man/latest/systemd-creds.html),
[systemd.io/CREDENTIALS](https://systemd.io/CREDENTIALS/)). A credential
encrypted with `systemd-creds --user` for a user unit does not qualify: it is
readable by every application of that user.

**What other applications can and cannot read under it.**

- **Cannot:** any process of another user that is not root and holds no
  capability over files or processes (`CAP_DAC_OVERRIDE`,
  `CAP_DAC_READ_SEARCH`, `CAP_SYS_PTRACE`, `CAP_SYS_ADMIN`). It cannot
  decrypt the encrypted file (the host key `/var/lib/systemd/credential.secret`
  is readable by root only, and an unprivileged `systemd-creds decrypt` of a
  system credential needs administrator authorization), cannot open the
  unit's credentials directory, and cannot read the proxy's memory. This
  includes the operator's own applications when they run as the operator's
  user, other services, and the agents on the host.
- **Cannot, at rest:** a copy of the disk or a backup, when the credential is
  bound to the TPM2: decrypting it needs that host's TPM2 as well as the host
  key. Bound to the host key only, a copy that includes
  `/var/lib/systemd/credential.secret` decrypts it, unless the disk is
  encrypted.
- **Can:** root and any process with the capabilities above; anyone who can
  start or change units (they can load the credential into a unit of their
  own); every process running as the unit's user (with a dedicated system
  user, also a shell an administrator opens with `sudo -u`; with
  `DynamicUser=yes`, only the unit's processes); and, when the credential is
  not bound to PCRs, whoever holds the whole machine and can boot it into
  another system (binding with `--tpm2-pcrs=7` ties it to the Secure Boot
  state, at the cost of encrypting it again after a firmware or key change).
- The boundary is the user id, not the binary: unlike the macOS Keychain's
  access list, nothing ties the key to `llm-api-proxy`'s code. Run as the
  operator's own user, the credential still keeps the key off the disk in
  clear, but any application of that user can read the credentials
  directory, and R1 does not hold.

**How the proxy uses it.**

- `serve-remote` reads `$CREDENTIALS_DIRECTORY/agent-harbor.llm-proxy-ca-key`
  when the variable is set and the file exists, **before** the OS store and
  `ca-key.pem`, and uses it when it is the key of `ca.pem`. It never writes,
  copies or moves it. A credential that is a symlink, is not a regular file,
  is readable by others, is writable by group or others, or belongs to
  another user than root or the proxy's own is refused, and the start fails.
  Group read is accepted on a root-owned credential only, because that is
  how the service manager shares a credential through an ACL entry (the group
  bits then show the ACL mask).
- A credential holding another CA's key (one encrypted before a `rotate-ca`)
  is skipped with a warning, and the key comes from the OS store or the file
  as before; a state directory holding no CA while the credential exists is
  refused rather than given a new CA.
- At every start and CA reload the proxy logs where the key came from and
  writes `ca-key-source.json` in its state directory (fields `sha256`,
  `source`, `credential`, `loaded_at`; `source` one of `systemd-credential`, `os-store`,
  `file`; no secret). `ah health --proxy-state-dir` runs outside the unit and
  cannot see the credential, so it reports the key as being in the
  credential (`key_storage: systemd-credential`) when that record names the
  credential and the fingerprint of the current `ca.pem`, or when it runs
  with the unit's `$CREDENTIALS_DIRECTORY` and reads the key itself. A
  `ca-key.pem` that remains beside the credential is a failing check.
- The record is a report, not proof. It shows that one start found the key
  in the credential, not that the encrypted credential the unit loads now
  still decrypts to it (it may since have been replaced, bound to other
  PCRs, or dropped from the unit), and anyone who can write the state
  directory can write it. So it only changes what `ah health` reports:
  `ah health fix-proxy-trust` deletes `ca-key.pem` beside a credential only
  when it reads the credential itself, through `$CREDENTIALS_DIRECTORY`,
  and the credential holds `ca.pem`'s key. On the record alone it keeps the
  file and names the command below. Writing the record grants nothing: who
  can write it can already delete `ca-key.pem`.

**The unit.** The repository ships no unit or module for `serve-remote`.
This is the supported shape, with the proxy's other options as the
deployment needs them (its `--credentials-dir` and `--credentials-config`
inside the state directory, since `ProtectHome=` hides `/home`; a listener
below port 1024 also needs `AmbientCapabilities=CAP_NET_BIND_SERVICE` and
that capability in the bounding set):

```ini
[Service]
User=ah-llm-proxy
ExecStart=/usr/bin/llm-api-proxy serve-remote --state-dir /var/lib/ah-llm-proxy ...
LoadCredentialEncrypted=agent-harbor.llm-proxy-ca-key:/etc/credstore.encrypted/agent-harbor.llm-proxy-ca-key
StateDirectory=ah-llm-proxy
StateDirectoryMode=0700
UMask=0077
NoNewPrivileges=yes
ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
PrivateDevices=yes
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictSUIDSGID=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
CapabilityBoundingSet=
```

**Migrating from `ca-key.pem`.** Nothing is lost at any step: the file stays
until the proxy has loaded the credential, and deleting it is the operator's
confirmation.

1. As root, encrypt the existing key under the credential's name (the name
   must match the id in `LoadCredentialEncrypted=`):
   `systemd-creds encrypt --with-key=host+tpm2 --name=agent-harbor.llm-proxy-ca-key <state-dir>/ca-key.pem /etc/credstore.encrypted/agent-harbor.llm-proxy-ca-key`
   (`--with-key=host` without a TPM2).
2. Add `LoadCredentialEncrypted=` to the unit and restart it. The start log
   says the key was loaded from the systemd credential and that a key file
   remains.
3. As root, run `ah health fix-proxy-trust` in the unit's credential
   context, a transient unit with the same user and the same
   `LoadCredentialEncrypted=` line, so that the service manager decrypts the
   credential exactly as the unit's next start will:
   `systemd-run --pty --wait --collect -p User=<the unit's User=> -p LoadCredentialEncrypted=agent-harbor.llm-proxy-ca-key:/etc/credstore.encrypted/agent-harbor.llm-proxy-ca-key ah health fix-proxy-trust --proxy-state-dir <state-dir>`.
   It checks the file and the credential against `ca.pem`, explains that
   the credential holds the identical key and asks before deleting
   `ca-key.pem` (`--yes` never deletes it, and without a terminal nothing
   is changed); `ah health` then reports `systemd-credential`. Run outside
   that context, it keeps the file and names this command. Keep the
   encrypted file: it is the only copy of the key from then on (back it up
   as such; it is useless without the host key and the TPM2).

On a host without a Secret Service, `ah health` and `ah health
fix-proxy-trust` name these steps when they find the key in the file.

**Rotation.** `serve-remote rotate-ca`, run as the unit's user, keeps the
new key in `ca-key.pem` on such a host (no store, so the fallback). The
running proxy reloads the new CA from the file and warns that the credential
is stale; the operator then repeats steps 1 to 3 for the new key.

**The fallback.** A host that does not adopt the credential keeps the
`0600` `ca-key.pem`, ideally owned by a dedicated system user, which keeps
it from other non-root users but stores it in clear text (on disk, in
backups). `ah health` reports it as failing, with the cause, and names the
credential.

### Installation hooks

"Installing Agent Harbor on macOS" runs, as the installing user,
`ah health fix-proxy-trust --yes`: every change is explained and made
without a terminal, the trust changes still need an administrator to approve
macOS's own dialog on the Mac's screen (decision Q107), and the one change `--yes` never makes is deleting a key file (that
stays the operator's confirmation, RLP-AREQ4). A failure does not fail the
installation; `ah health` keeps reporting it.

| Installation path                    | Hook                                                                                                                                          |
| ------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------- |
| Homebrew cask (DMG app)              | ✓ `postflight` of `packaging/homebrew/agent-harbor.rb.cask`                                                                                   |
| Homebrew formula (CLI)               | ⚠ A formula cannot make a privileged change (its `post_install` runs sandboxed), so the formula's `caveats` name `ah health fix-proxy-trust` |
| DMG drag-install, Nix-built app, Nix | ☐ No installer step exists; until the app's first-launch setup runs the command, `ah health` names it                                         |

## Decisions

Resolved open questions of this part. The index of every decision
(Q1-Q44) is in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

- **Go clients on macOS.** Go ignores `SSL_CERT_FILE` on macOS, so Go-based
  agents need the CA in the user's login keychain trust settings or an
  agent-specific option. Which agents are affected is tracked in
  [3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md](3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md).

  _Resolved (Q11):_ an affected agent (`agy`) fails the launch on macOS
  with a diagnostic; a launch never modifies the keychain.

  _Amended (2026-10-23, operator decision, RLP-AREQ2):_ installation, not
  the launch, makes the proxy CAs trusted on macOS, so a Go agent there can
  be served. A launch still never modifies the trust settings; an agent
  whose CA is not trusted fails with a diagnostic naming
  `ah health fix-proxy-trust`
  ([§ CA trust and key custody](#-ca-trust-and-key-custody)). 🚧
  Implemented: the Q11 refusal is lifted, and the launch checks the trust
  instead (macOS verification pending).

- **Which agents need the system trust on macOS**
  ([Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md) G3). Codex,
  grok and Claude Code were not refused on macOS but had never run there,
  and grok was trusted only through `SSL_CERT_FILE` / `CURL_CA_BUNDLE`,
  which a native client need not honour.

  _Research (each agent's own TLS stack):_
  - **Claude Code** (2.1.300) is a Bun-compiled binary. Bun verifies against
    its bundled roots plus `NODE_EXTRA_CA_CERTS` on every platform, so the
    per-process variable the launch already sets suffices on macOS.
  - **Codex** (codex-rs at `a9b0815167`, `http-client/src/custom_ca.rs`):
    reqwest with rustls and `rustls-tls-native-roots`. It loads the platform
    roots with `rustls-native-certs` (on macOS the Keychain's trusted
    certificates; `SSL_CERT_FILE` replaces them when set) and **adds** the
    PEM of `CODEX_CA_CERTIFICATE` (else `SSL_CERT_FILE`) to them, on every
    platform. The launch sets `CODEX_CA_CERTIFICATE` to the CA and
    `SSL_CERT_FILE` to the augmented bundle, so no system trust is needed.
  - **grok** (1.0.52, read from the binary): rustls 0.23 under reqwest, with
    its own extra-CA loader (`xai-grok-extra-ca`) that reads
    `GROK_EXTRA_CA_BUNDLE` and `SSL_CERT_FILE` and adds their certificates
    to its HTTP client as extra roots, beside the native roots, whatever the
    platform verifier. Per-process trust therefore works on macOS.

  _Resolved (Q41, 2026-10-24):_ none of the three needs the system trust on
  macOS; `verifies_only_against_system_trust` stays `agy` alone (Q11). The
  remote-mode launch keeps setting the per-process variables, and also sets
  `GROK_EXTRA_CA_BUNDLE` to the verified proxy CA for grok, so a bundle the
  operator exported for grok cannot take its place. A launch still never
  modifies the trust settings. The real-binary checks of Codex, grok and
  Claude Code have macOS counterparts (`e2e_macos_real_*` in
  `crates/ah-cli/tests/held_login_remote_launch_e2e.rs`) that run with a
  fresh CA the macOS trust settings have never seen, so a completed turn
  there shows per-process trust.

- **CA name constraints after an upgrade.**

  _Resolved (Q26):_ the auth hosts join the intercepted set, so they join
  the CA's name constraints. A proxy whose current CA predates that keeps
  serving everything else and refuses a capture session for a held Codex or
  Grok account with `remote_proxy_ca_rotation_required` until the operator
  runs `serve-remote rotate-ca`. Such a CA routes neither auth host, and a
  `CONNECT` to one is refused with the same code.

  _Amended (Q32, 2026-10-22):_ the check is per host.
  `oauth2.googleapis.com` and the identity host `www.googleapis.com` joined
  the set after `auth.openai.com` and `auth.x.ai`, so a CA rotated for Q26
  permits the first two and not these. Each such host the CA permits is
  routed, each one it does not is refused (`CONNECT` and capture session
  alike) with `remote_proxy_ca_rotation_required`, and a capture session is
  refused only when its placeholder needs a host the CA does not permit: a
  held Codex or grok account keeps working under a Q26 CA, and an agy Google
  account needs the rotation.

- **Which device token a launch uses.** A fleet deployment found that
  `ah servers proxy register` issued a token that no launch read: launches
  issued and cached their own, so every device held two tokens and revoking
  the registered one changed nothing.

  _Resolved (Q28, 2026-10-22):_ one token per device and vouching server, in
  the device token store that launches already used
  ([§ Device authentication](#device-authentication)). `register` (for this
  device, without `--output`) writes the token there instead of printing it,
  and revokes the token it replaces; `--output` and `--device-id` of another
  device keep their behaviour (a file, or a value printed once, for use
  elsewhere). A launch with an empty store registers the device itself; an
  expired token is renewed; a token the proxy refuses fails the launch with a
  diagnostic and is never replaced automatically (previously exactly one
  replacement was issued), so revoking a token stops the device until it
  registers again. Without `--server`, `ah servers proxy` uses
  `llm-proxy.server` when it is set (the server launches use), else the
  server `ah login` resolves. No flag is added.

- **Device tokens over plain HTTP.** The issue response carries the token, so
  a hub reached at `http://` over a network puts it on the wire in clear text.

  _Resolved (Q29, 2026-10-22):_ refused on both sides unless the operator
  allows it ([§ Device authentication](#device-authentication)): `ah` will not
  request a device or service token from a non-loopback `http://` server, and
  the server will not issue one over plain HTTP to a non-loopback peer. The
  setting is a configuration key, not a flag, and the same key on both
  sides: `llm-proxy.allow-plain-http` (device configuration; server TOML).
  _Rationale._ The server has no TLS listener of its own, so "not TLS" on the
  server means "a non-loopback peer, or a same-host front end that says the
  client used `http`". Introspection is not refused by the server: the token
  is in the request, so a refusal would come after it crossed; the proxy's
  client already refuses a non-loopback `http://` server.

- **A proxy with several public names.** `serve-remote` accepts several
  `--public-name` values, but devices refused any CA permitting more than the
  proxy URL's host, or permitting an IP address, so a proxy reachable under a
  LAN name and an overlay name could not be used.

  _Resolved (Q30, 2026-10-22):_ a device accepts a CA whose extra permitted
  names are the public names the server's report declares, provided the URL
  host is among the permitted names, every IP subtree is a single declared
  address and no extra DNS subtree has fewer than two labels (except
  `localhost`); an unconstrained CA is still refused
  ([§ Certificate distribution](#certificate-distribution), with the
  rationale). The auth hosts and LLM hosts stay permitted as intercepted
  hosts.

- **The Linux secret store of the proxy CA key.** The Nix build did not link
  the Secret Service on Linux, so `serve-remote` always kept its CA key in a
  `0600` file, and `ah health` blamed the host ("this host has no OS secret
  store") even where a Secret Service was running.

  _Resolved (Q52, 2026-10-25):_ the promised Linux store is the Secret
  Service, and the Nix packages for Linux link it (`ah-cli`'s
  `vault-os-keychain` feature, in the same cargo invocation that builds
  `llm-api-proxy`, so both binaries get it; its libdbus is vendored, so no
  system library is added). The owner-only file stays the fallback where
  the store cannot be used, and `ah health` names the store's own reason,
  telling a build without the store from a host without one
  ([§ CA trust and key custody](#-ca-trust-and-key-custody), "Linux builds"
  and "The fallback, as it stands"). This decision records the current
  state only: whether RLP-AREQ3 must also hold on a headless Linux proxy
  host was left open for the operator, and is answered by Q62 below.

  _Rationale._ The dependency was already in the lock file and behind a
  feature for exactly this purpose; enabling it in the packaged build is the
  smallest change that makes the specified store reachable. The static musl
  builds are left without it because the vendored libdbus has not been
  verified against static musl linking.

- **A secret store for the proxy CA key on a headless Linux host.** Q52 left
  a headless Linux proxy host with its CA key in an owner-only `ca-key.pem`,
  which any process of the user can read, because no Secret Service is
  unlocked there after a reboot. The operator asked for a store that other
  applications on the host cannot read and that still lets the proxy start
  after a reboot (RLP-AREQ3); meanwhile the host keeps the file.

  _Resolved (Q62, 2026-10-26):_ on such a host the key is an encrypted
  systemd credential, `agent-harbor.llm-proxy-ca-key`, of a `serve-remote`
  system unit running under a dedicated user, encrypted against the host key
  and the TPM2 where there is one, and loaded with
  `LoadCredentialEncrypted=`. `serve-remote` reads it from
  `$CREDENTIALS_DIRECTORY` before the OS store and the file and never writes
  it; it records where it found the key so that `ah health` can report it;
  `ah health fix-proxy-trust` names the migration steps and deletes the key
  file only when, run in the unit's credential context, it reads the
  credential itself and finds `ca.pem`'s key there, and the operator
  confirms.
  The owner-only file stays the documented fallback, still reported as
  failing ([§ A headless Linux proxy host](#a-headless-linux-proxy-host),
  which also states exactly who can and cannot read the key under it). No
  `ah` flag is added.

  _Rationale._ It is the only candidate that meets both requirements: the
  Secret Service fails both (no unlock without a person, no binding to an
  application), kernel keyrings do not survive a reboot, sealing with the
  TPM2 ourselves would rebuild what the service manager already does, and a
  file owned by a dedicated user meets the first requirement against other
  users only while leaving the key in clear text on disk. The boundary it
  draws is the user id, which is why the unit must run under a user of its
  own.
