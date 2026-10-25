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

- **At installation.** The installer's privileged step creates the device
  CA (key straight into the Keychain) and adds its certificate to the System
  keychain as a root trusted for SSL only
  (`security add-trusted-cert -d -r trustRoot -p ssl`). On a device that is already enrolled with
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
key is (OS store, file, missing; devices hold no remote key), and on macOS
whether it is trusted for SSL, plus any stale CA Agent Harbor trusted. A
failing entry makes the section a warning and names
`ah health fix-proxy-trust`.

**The repair command.** `ah health fix-proxy-trust`
([CLI/repo.md](CLI/repo.md#ah-health-fix-proxy-trust)) makes those checks
pass. For each failing check it prints what it will change and why, asks,
and only then changes it:

1. creates a missing device CA, with its key straight into the OS store;
2. moves a key stored in a file into the OS store, reads it back and
   compares it, and then asks separately before deleting the file. A
   declined deletion keeps the file and is reported as still failing;
3. on macOS, trusts each current CA and removes the trust of the stale ones
   Agent Harbor added. These changes need administrator rights, obtained
   through the macOS authorization prompt in a graphical session and through
   `sudo` on a terminal without one.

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
  a release build cannot be told to keep a CA key in a file.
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
  from a host without one. On such a host RLP-AREQ3 does not hold (any
  process of the user can read the file); whether a headless Linux proxy
  host must meet RLP-AREQ3 by other means is an open question owned by the
  operator ([Remote-LLM-Proxy.md § Open Questions](Remote-LLM-Proxy.md#open-questions)).
- **Launch check.** A remote-mode launch of `agy` on macOS reads the system
  trust of the verified remote CA (admin, then user trust domain) after the
  CA is verified and before the agent starts, and fails naming
  `ah health fix-proxy-trust` unless it is trusted for SSL.

### Installation hooks

"Installing Agent Harbor on macOS" runs, as the installing user,
`ah health fix-proxy-trust --yes`: every change is explained and made
without a terminal, administrator rights come from the macOS authorization
prompt, and the one change `--yes` never makes is deleting a key file (that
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
  host is left open for the operator
  ([Remote-LLM-Proxy.md § Open Questions](Remote-LLM-Proxy.md#open-questions)).

  _Rationale._ The dependency was already in the lock file and behind a
  feature for exactly this purpose; enabling it in the packaged build is the
  smallest change that makes the specified store reachable. The static musl
  builds are left without it because the vendored libdbus has not been
  verified against static musl linking.
