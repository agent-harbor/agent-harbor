<!-- cspell:ignore PLCS Argon Poly XChaCha dalek openmls Shamir hmac salamanders rewrap kek deks libsodium DPAPI keyring esapi orchestrator reauth claudeai webauthn totp passkey passkeys Bitwarden keypairs footgun HKDF libsecret CTAP Filippo Valsorda unlockable -->

# Platform Login and Credential Sync

## Summary

This document specifies `ah login` / `ah logout` and the end-to-end (E2E)
encrypted **credential vault** that they bootstrap. When a user logs in to the
Agent Harbor commercial platform from any machine, that machine is enrolled as a
trusted **device** of the user's vault, the user's credentials are synced to it,
and they become available to every agent session on every executor the user
controls — without the Agent Harbor platform or its operators ever being able to
read them.

The vault extends the existing local [Credentials Management](Credentials-Management.md)
registry (`accounts.toml` + `keys/{account}/{agent}.json`) into a synced,
zero-knowledge store. It adds:

- **Cross-executor sync** of agent credentials, encrypted client-side.
- **Flexible unlocking**: passwordless, passphrase-based, or delegated to a
  system service (macOS Keychain, Windows DPAPI/Credential Manager, Linux Secret
  Service / kernel keyring, TPM 2.0, or a WebAuthn/passkey authenticator).
- **Team sharing**: credentials shared within a team, with cryptographically
  enforced "one authorized refresher, all members read" semantics.
- **Credential refresh automation**: per-agent refresh flows that run locally or
  remotely (driving a browser on an executor through the WebUI remote desktop),
  with 2FA exposed as a pluggable **authenticator service** in the automation
  API.

The platform is a **blind relay and metadata authority**: it stores only
ciphertext and wrapping blobs, authenticates devices and team membership, orders
updates, and records an audit log of _metadata_ events. It never holds a key
that can decrypt a secret.

## Goals and Non-Goals

### Goals

- A single `ah login` that authenticates to the platform, enrolls the current
  machine as a vault device, and pulls the user's (and their teams') credentials.
- Zero-knowledge guarantee: platform operators cannot decrypt any credential,
  even with full database access.
- Per-user choice of unlock method, reconfigurable after enrollment, including
  full delegation to an OS keystore so day-to-day use is passwordless.
- Team-shared credentials with correct add-member / remove-member / rotate
  semantics and an authorized-refresher model.
- Automated credential refresh/rotation per third-party agent, runnable locally
  or via remote desktop on an executor, with 2FA/passkey services modeled as
  swappable automation-API providers.

### Non-Goals

- Replacing platform user authentication (email/password, passkey, OAuth, SSO,
  JWT) — that already exists in the `platform/` submodule
  ([Platform-Commercial.md](Platform-Commercial.md),
  [Platform-Hosted-Front-Door-and-Identity.md](../platform/specs/Platform-Hosted-Front-Door-and-Identity.md)).
- The OSS single-user hub's WebUI password and passkey sign-in
  ([Self-Hosted-Fleet.md §3.9](Self-Hosted-Fleet.md#39-browser-access-to-the-hubs-webui-optional)) is
  not a vault unlock method, and not platform identity. `ah login` does not
  use it: it signs in with the hub's API key (Self-Hosted-Fleet §3.1).
- Replacing executor enrollment / mTLS identity (the unattended `ah login`,
  `ah-identity-provider`) — that is machine-to-control-plane PKI, a separate
  concern from user credentials.
- Managing the lifecycle of the upstream secrets themselves (e.g., it does not
  decide when a GitHub token must be rotated); it stores, syncs, shares, and can
  _drive_ refresh, but the provider remains the source of truth for validity.

## Authoritative Requirements `[status:proposed]`

Stated by the operator on 2026-10-30 and captured here as proposed. They become
authoritative only when the developer confirms them
([Spec-Driven-Development](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)).
The design that serves them is
[WebUI Door Gate and App-Brokered Access](#webui-door-gate-and-app-brokered-access).

### PLCS-AREQ1: An unauthenticated WebUI session sees no internal page

A browser session that holds no valid credential is stopped at the door: it is
sent to sign-in and receives no internal page, page shell, route code or data,
and no in-page placeholder that stands in for a page it may not see. Observed:
a direct visit to any internal route (for example `/portal/account-limits`)
without a credential ends on the sign-in page, and no response in that exchange
carries internal markup, internal route code or internal data. This holds for a
typed URL, a deep link, an expired or revoked session, and the back button. Why:
the operator reached `/portal/account-limits` unauthenticated and the page
rendered, with "Sign in to see your account limits" inside it. If authentication
fails, the user does not see internal pages at all.

### PLCS-AREQ2: Even the local WebUI is reachable only through the app by default

By default the WebUI served on the user's own machine accepts only credentials
that the Agent Harbor app can obtain and a bare browser, another local user or
another local process cannot. The intended entry point is the app, not the raw
WebUI address. The one-time-link flow of `ah webui --open` remains available as
a developer and escape-hatch path that the user opts into explicitly and is
warned about. Observed: with default settings, a browser pointed at the WebUI
address without the app reaches the sign-in page and nothing else; a process
that does not hold the app's credential cannot obtain a session; and when the
secure store that holds the credential is unavailable, access is refused with a
message that names the escape hatch, not silently downgraded.

## Relationship to Existing Systems

Agent Harbor has three pre-existing, deliberately separate credential surfaces.
This initiative adds a fourth and wires it to the first.

| Surface                                                                     | Scope                                                                                                                                  | Owner                                            | This doc                             |
| --------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------ | ------------------------------------ |
| `ah credentials …` ([Credentials-Management.md](Credentials-Management.md)) | Third-party **agent** tokens (Codex, Claude, Cursor, Gemini…), stored locally, optionally AES‑256‑GCM + Argon2id encrypted per account | `ah-credentials`, `ah-cli`                       | **Extended** into a synced E2E vault |
| Platform user auth ([Platform-Commercial.md](Platform-Commercial.md))       | Human identity for `agent-harbor.com` (email/passkey/OAuth/SSO → JWT)                                                                  | `ah-auth` (platform submodule)                   | **Consumed** by `ah login`           |
| Executor enrollment ([Executor-Enrollment.md](Executor-Enrollment.md))      | Machine ↔ control-plane mTLS identity (SPIFFE/Vault/Files/Exec)                                                                       | `ah-identity-provider`, `ah-enroll-config`       | **Unrelated** (kept separate)        |
| **Credential vault** (this doc)                                             | E2E-encrypted sync + team sharing of the agent tokens above                                                                            | new `ah-vault` crates + platform `ah-vault-sync` | **New**                              |

The vault is a **superset of the local registry**. When the user is not logged
in, `ah credentials` behaves exactly as today (local-only). After `ah login`,
the same registry is mirrored as encrypted objects in the vault and synced; the
on-disk layout, account model, and the [AH-Managed Agent Homes freshness
rules](Credentials-Management.md#ah-managed-agent-homes-and-subscription-token-refresh)
are preserved. Removing the platform leaves a fully functional local product
(the architectural principle stated in [Platform-Commercial.md](Platform-Commercial.md)).

## CLI Surface

### `ah login`

```
ah login [--server <NAME|URL>] [--device-name <NAME>]
         [--unlock <auto|password|os-keychain|tpm|passkey>]
         [--no-sync] [--browser] [--device-code] [--json]
```

`ah login` performs, in order:

1. **Authenticate to the platform.** The CLI does not invent a parallel identity
   system — it consumes the platform's existing login options
   ([Platform-Hosted-Front-Door-and-Identity.md](../platform/specs/Platform-Hosted-Front-Door-and-Identity.md):
   email/password, passkeys/WebAuthn, social OAuth, enterprise OIDC/SAML SSO, 2FA)
   and obtains a platform access + refresh token stored via `ah-rest-client`'s
   `AuthMethod::Bearer`. The CLI **auto-selects** between two acquisition modes
   by capability; `--browser` and `--device-code` force one. The default is
   adaptive, not a fixed mode: the CLI uses the local-browser flow when a usable
   browser and a TTY are present, and the device flow otherwise. (This is the
   single normative statement of the default; [CLI/login.md](CLI/login.md) states
   it the same way.)
   - **Local browser + PKCE (`--browser`) — the interactive default.** When a
     usable browser and a TTY are present, `ah login` opens the platform sign-in
     page with an `Authorization Code + PKCE` (RFC 7636) loopback redirect —
     fewer copy/paste steps. This is auto-selected in that case; `--device-code`
     overrides it (e.g. to approve in the user's primary browser on another
     device where their passkeys/password-manager live).
   - **Device flow — the headless/SSH-safe fallback.** `ah login` requests a
     device code and prints a short verification URL + user code (GitHub-style);
     the user opens that URL in _any_ browser on _any_ device, authenticates
     there with whichever platform method their org allows (including
     passkey/SSO/2FA), and approves; the CLI polls the token endpoint until
     approval. This is the **only** mode that works on a headless box reached
     solely over SSH, so it is what the CLI falls back to when no usable local
     browser is detected. It requires a new platform endpoint (see note below).

   `--no-sync` stops after this step (platform session only, no vault).

   **Side effect: this machine joins the user's fleet.** Persisting the
   platform session is also what makes the host reachable. The per-user daemon
   watches the session store and, whenever a session exists for a server,
   enrolls this host as an owner-scoped executor of that server for as long as
   the daemon runs — no operator enrollment, no bootstrap token, no administrator. The
   mechanism is normative in
   [Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine);
   its daemon-side lifecycle is in
   [Auto-Daemonization.md](Auto-Daemonization.md) §_Automatic fleet
   enrollment_. `ah login` pokes a running daemon (and spawns one if absent) so
   the enrollment takes effect immediately, and `ah logout` tears it down and
   wipes that enrollment's identity material.

   This is why the executor-enrollment row of the table above says
   "Unrelated (kept separate)" about the **PKI**, not about the **trigger**:
   the mTLS identity model is still entirely separate from the user's vault
   keys, but the user-visible act that starts it is now the same `ah login`.
   `--no-sync` does not disable it — it only skips the vault; suppress fleet
   enrollment with `ah server remote-tasks disable` (`daemon.accept-remote-tasks`).

2. **Unlock or create the vault identity.** On first login the CLI generates the
   user's vault key material (see [Cryptographic Architecture](#cryptographic-architecture))
   and the chosen unlock path. On a subsequent login from a **new** device, the
   device generates its own keypair and requests enrollment (see
   [Device Enrollment](#device-enrollment-and-trust)).
3. **Enroll this machine as a device** and publish its public keys. Platform
   **JWT issuance and vault enrollment are decoupled**, because the UMK wrap can
   only be performed by a device that actually holds the unwrapped UMK — and the
   `agent-harbor.com` web app is a **blind relay that never possesses the
   plaintext UMK**, so a browser (e.g. an SSO login on a phone that has never run
   `ah`) **cannot** wrap it. The browser approval therefore does two things: it
   grants the **platform session** (the JWT), and it records a **pending
   device-enrollment request** carrying the new device's name, public key, and
   verification fingerprint. The UMK wrap is completed by an **already-enrolled
   `ah` instance that holds the unwrapped UMK**:
   - If the human approves on a device that is itself running an enrolled `ah`
     (the common laptop case), that CLI performs the wrap immediately after the
     approval — the experience is still a single approval.
   - Otherwise (approval on a browser-only phone, or a headless box whose only
     other enrolled device is elsewhere), the pending request waits until the
     user runs **`ah credentials device approve <fingerprint>`** on any enrolled
     device, which wraps the UMK to the new device's public key and signs it.
     The new device polls, receives its wrapped UMK once the request is approved,
     and only then proceeds to sync. The headless box still never types an unlock
     secret interactively; it simply waits for the wrap from a device that can
     actually produce it.
4. **Sync** the user's and teams' encrypted credential objects to the local
   registry (`vault_bridge::materialize_into_registry`) and managed browser
   profiles (`vault_bridge::materialize_browser_profiles_from_vault`), then
   verify they decrypt under the unlocked key. When triggered from the
   first-use onboarding wizard ([User-Onboarding.md](User-Onboarding.md)),
   this immediate post-login sync runs at the start of onboarding (Step 1 in
   TUI, Step 2 in GUI) so subsequent onboarding steps automatically skip
   importing coding-agent credentials and browser sessions that were already
   imported and synced from the user's vault.

`--unlock auto` selects the strongest unlock backend available on the host
(passkey > OS keystore > TPM > password), which is the recommended default; an
explicit value pins the backend. The chosen method is persisted and can be
changed later with `ah credentials unlock-method`.

> **Alignment note — new platform endpoint required.** Every login option above
> exists or is planned in the platform specs _except_ the device-authorization
> grant, which the platform does not yet implement (its OAuth surface is
> redirect/callback + struct-only scaffolding). Supporting headless/SSH login
> therefore adds an **OAuth 2.0 Device Authorization Grant (RFC 8628)** to the
> platform: `POST /api/v1/auth/device/code` (issue `device_code` +
> `user_code` + `verification_uri`), a `verification_uri` approval page reusing
> the existing browser sign-in plus the device-enrollment **consent** (the page
> records the pending enrollment request; it never handles UMK plaintext — the
> wrap is done by an enrolled `ah` instance, step 3), and
> `POST /api/v1/auth/device/token` (poll, returning the same JWT
> `TokenPair` `ah-auth` already issues). This reuses `ah-auth`'s existing token
> machinery; only the grant + approval UI are new. See milestone M2.

### Headless / SSH executors

A headless executor reached only over SSH cannot open a browser, cannot show a
system passkey prompt, and has no interactive OS keychain. The supported paths:

- **Interactive enrollment via device flow (the auto-selected mode here).** A
  headless box has no usable local browser, so `ah login` falls back to the
  device flow automatically; `--device-code` forces it when autodetection is
  unreliable. Run `ah login` over SSH; approve on a laptop/phone. The browser approval grants the platform JWT and
  queues the pending device-enrollment request; the UMK is wrapped to the headless
  device's keypair by an already-enrolled `ah` instance (automatically if the
  approving laptop runs `ah`, otherwise via `ah credentials device approve
  <fingerprint>`, step 3). The box never needs a human to type an unlock secret.
  The device keypair at rest is sealed with **`--unlock
tpm`** (TPM 2.0) where available, so subsequent unlocks are non-interactive and
  bound to that host; absent a TPM, a passphrase is read from a prompt or
  `AH_VAULT_PASSPHRASE`/a file referenced by `--passphrase-file`.
- **Non-interactive / CI provisioning.** Fully unattended hosts (no human to
  approve) use a pre-provisioned, **TPM-sealed device enrollment** baked in at
  image-build or first-boot, plus a platform **API key**
  (`AuthMethod::ApiKey`, the platform's existing programmatic credential) for the
  session token. Such a device is enrolled out-of-band by an admin's trusted
  device, which wraps the UMK to it; the headless host only ever holds
  TPM-sealed material.

`ah login` is idempotent: re-running on an already-enrolled device refreshes the
platform token and runs a sync.

### `ah logout`

```
ah logout [--server <NAME|URL>] [--forget-device] [--wipe] [--all] [--json]
```

- Default: revoke the local platform session token and **lock** the vault (drop
  the cached unlock key from memory and from any session keystore entry). Synced
  ciphertext stays on disk for offline use but cannot be decrypted until the next
  unlock.
- `--forget-device`: additionally de-enroll this machine from the vault
  (notifies the platform to drop the device's wrapped key and public keys). Other
  devices are unaffected. This is the clean "I'm done with this machine" path.
- `--wipe`: also delete the synced ciphertext and local registry copies for this
  user from disk.
- `--all`: revoke sessions on all of the user's devices (a remote sign-out;
  forces re-unlock everywhere). Requires re-authentication.

### Supporting `ah credentials` subcommands

The vault is operated through additions to the existing `ah credentials` group,
keeping a single mental model:

```
ah credentials sync            [--push|--pull|--status] [--dry-run]
ah credentials device          list | rename <id> <name> | revoke <id>
ah credentials unlock-method   show | set <method> [backend flags] | rotate
ah credentials unlock          [--remember <duration>]      # unlock for this session
ah credentials lock                                          # forget cached key now
ah credentials share           <account> --team <team> [--refresher <member>]
ah credentials unshare         <account> --team <team>
ah credentials recovery        export | rotate | shard --threshold <k> --of <n>
ah credentials refresh         <account> [--remote] [--executor <id>] [--mode native|web]
```

`ah credentials add/import/list/remove/verify/reauth/encrypt/decrypt` keep their
[existing M4 semantics](Credentials-Management.md#cli-commands); when logged in,
mutations are additionally encrypted and queued for sync.

## Cryptographic Architecture

### Threat model

- **Honest-but-curious / fully-compromised server.** The platform sees all
  ciphertext, wrapping blobs, public keys, and membership metadata, and may be
  malicious. It must not be able to decrypt any secret, nor forge a credential
  that a client will accept as authentic.
- **Network attacker.** Defeated by TLS plus the E2E layer; the E2E layer is the
  real boundary.
- **Lost device / removed team member.** A removed member retains any plaintext
  they already decrypted; the design must make _future_ access cryptographically
  impossible and must _drive_ upstream rotation for true revocation.
- **Endpoint compromise** of a device while unlocked is out of scope to fully
  prevent (the agent must use the plaintext), but blast radius is limited by
  per-secret keys, hardware-bound unlock, and audit.

### Key hierarchy

Envelope encryption with per-secret data keys is the core design decision; it is
what makes sharing and rotation cheap. The hierarchy (mirroring the converging
practice of 1Password, Bitwarden, and Vault Transit):

1. **Root Unlock Key (RUK).** Never leaves the device, never sent to the server.
   Produced by whichever unlock path is configured (passphrase + Secret Key, OS
   keystore, TPM, or passkey PRF — see [Unlock Paths](#unlock-paths)). Its only
   job is to unwrap the UMK.
2. **User Master Key (UMK).** A random 256-bit key. Stored server-side **only**
   as ciphertext, wrapped once per enrolled device / unlock path / recovery key.
   It encrypts the user's personal secrets and is the root of the user's identity.
3. **User identity keypairs.** An **X25519** keypair (for receiving wrapped keys)
   and an **Ed25519** keypair (for signing). Private keys are wrapped under the
   UMK; public keys are published to the platform.
4. **Per-secret Data Encryption Key (DEK).** A fresh random 256-bit key per
   credential object. The credential ciphertext is sealed under its DEK; the DEK
   is wrapped under the UMK (personal secret) or under a **Team Key** (shared
   secret — see [Team Sharing](#team-sharing-model)).

Because each secret has its own DEK: sharing a secret = re-wrap one DEK to a new
recipient; rotating a secret = new DEK + re-encrypt that one object; nothing else
is touched.

### AEAD and key commitment

- **AEAD: XChaCha20-Poly1305** with 256-bit keys. Its 192-bit random nonce
  removes the nonce-reuse footgun of AES-GCM's 96-bit nonce, runs in constant
  time without AES-NI (important for a heterogeneous ARM/x86 executor fleet), and
  is a Vault Transit key type. `aes-256-gcm` is supported as a hardware-accelerated
  alternative where AES-NI is guaranteed.
- **Key commitment.** ChaCha20-Poly1305 / AES-GCM are _not_ key-committing — an
  attacker who controls keys can craft one ciphertext that decrypts validly under
  two keys ("invisible salamanders" / partitioning-oracle attacks). In a
  multi-recipient secrets manager this matters, so every sealed object carries an
  explicit **HKDF-SHA-256-derived commitment tag** bound to the DEK, verified on
  decrypt. (See references at the end.)
- **Key derivation.** All non-password derivation uses **HKDF-SHA-256** with an
  explicit domain-separation `info` string per purpose (e.g.
  `"AH/vault/umk-wrap/v1"`, `"AH/vault/commit/v1"`).

### Object binding

The relay stores and serves every vault object under an object id and a
version, and an object version can be a deletion or holder tombstone. The relay
can keep every ciphertext a vault ever pushed, so nothing it says about an
object can be trusted on its own account. It could serve an old ciphertext
labelled with a version above the version floor
([Credential-Threat-Model.md](Credential-Threat-Model.md) control 8), which
brings a deleted secret back. It could replay a tombstone over an object that
was created again after it, or move a ciphertext to another object id or
another vault. A vault object is therefore sealed in **format 2**: the AEAD
associated data of the object binds four values, and a ciphertext opens only
under the values it was written with.

- **`vault_id`**, a non-empty byte string. For a personal object it is the
  ASCII text `personal:` followed by the 64 lowercase hex digits of the vault
  fingerprint: SHA-256 over `AH/vault/device-fingerprint/v1`, the identity
  X25519 public key and the identity Ed25519 public key of `vault/umk.json`
  (`Vault::vault_fingerprint`). It is not the `vault_fingerprint` a proxy
  reports in its registration, which hashes the Ed25519 key alone
  ([Remote-LLM-Proxy-Held-Login-Custody.md](Remote-LLM-Proxy-Held-Login-Custody.md)).
  Every device of one vault computes the same value and no other vault has it.
  It changes only with the identity keypairs, which a device revocation
  replaces while it re-encrypts every personal object under a fresh DEK
  ([Device Enrollment and Trust](#device-enrollment-and-trust)), and the
  revocation seals each object it re-encrypts under the new vault id. For a
  shared object it is `team:` followed by the team id, because members of
  different vaults open it.
- **`object_id`**, a non-empty byte string: the id the relay stores the object
  under, the sanitized single path component (`acct_work_claude`).
- **`version`**, an unsigned 64-bit integer: the relay version the object is
  written at, from 1. An object that is never synced (a session credential, a
  payment method, a projection envelope) is bound at version 0, which no relay
  object has, and is not in the sync ledger.
- **`tombstone`**, one byte: `0x01` when the payload is a deletion or holder
  tombstone (`"tombstone": true` in an `ah-registry-credential/v1` payload,
  [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md#deleting-an-account-across-devices)),
  `0x00` otherwise. The payload's own `tombstone` field is sealed with it, so
  the relay can change neither. Binding the flag puts the kind of object into
  the AEAD: a reader learns from the AEAD, and not only from its payload
  parser, whether it holds a tombstone, and a ciphertext sealed as one kind
  never opens as the other, whatever a later payload schema or parser makes of
  its content.

An object is two AEAD blobs: the DEK sealed under the UMK or the Team Key (the
DEK wrap) and the payload sealed under the DEK. Their associated data are,
with `‖` for concatenation and `u64be` an unsigned 64-bit big-endian integer:

```text
dek_wrap_ad = "AH/vault/dek-wrap/v2"
            ‖ u64be(len(vault_id))  ‖ vault_id
            ‖ u64be(len(object_id)) ‖ object_id
            ‖ u64be(version)
            ‖ tombstone
            ‖ SHA-256(payload)

payload_ad  = "AH/vault/secret/v2"
            ‖ u64be(len(vault_id))  ‖ vault_id
            ‖ u64be(len(object_id)) ‖ object_id
            ‖ tombstone
```

`SHA-256(payload)` is the 32-byte SHA-256 digest of the whole payload blob,
header included. Each variable field is length-prefixed and each other field
has a fixed width, so no two bindings encode to the same bytes, and the two
prefixes keep a DEK wrap from opening as a payload. For vault id `team:ops`,
object id `acct_work_claude`, version 7, a live object and, standing in for a
payload blob, the three bytes `abc`:

```text
dek_wrap_ad = 41482f7661756c742f64656b2d777261702f7632
              0000000000000008 7465616d3a6f7073
              0000000000000010 616363745f776f726b5f636c61756465
              0000000000000007 00
              ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
payload_ad  = 41482f7661756c742f7365637265742f7632
              0000000000000008 7465616d3a6f7073
              0000000000000010 616363745f776f726b5f636c61756465
              00
```

For a tombstone the tombstone byte of each is `01`. Both blobs use the AEAD
wire format of `ah_vault_crypto::aead`:

```text
"AV" ‖ FORMAT ‖ ALG_ID ‖ NONCE ‖ COMMIT_TAG ‖ AEAD ciphertext and tag
AEAD associated data = "AV" ‖ FORMAT ‖ ALG_ID ‖ NONCE ‖ COMMIT_TAG
                     ‖ u64be(len(ad)) ‖ ad
```

`ALG_ID` is `0x01` for XChaCha20-Poly1305 (24-byte nonce) or `0x02` for
AES-256-GCM (12-byte nonce), and `COMMIT_TAG` is the 32-byte key-commitment tag
above. `FORMAT` is `0x02` for the DEK wrap and the payload of a vault object,
whose `ad` is exactly `dek_wrap_ad` or `payload_ad`. `0x01` is the generic
format, whose `ad` is the caller's own: key wraps (UMK, identity keys, recovery
paths), the chat history store and the other users of the AEAD, and vault
objects in format 1, which carry the constant `AH/vault/dek-wrap/v1` and
`AH/vault/secret/v1` and bind none of the four values. Both blobs of one vault
object are always written in the same format. The header is part of the
associated data, so a changed `FORMAT` byte fails authentication.

**The version is bound by the DEK wrap.** An object's version advances without
its content changing: a Team Key rewrap leaves the payload byte-for-byte
unchanged ([Membership and rotation](#membership-and-rotation)), and a write
refused with `409` is written again at the stored version + 1
([Sync Protocol](#sync-protocol)). Each of these needs the KEK but not the
plaintext, and rewrites only the DEK wrap, so the DEK wrap carries the version
and the payload carries the three values that never change for one payload. The
DEK wrap also carries the digest of the payload blob, so it opens next to that
one payload only, and a rewrite of the DEK wrap keeps the digest. Every content
write uses a fresh DEK, and key commitment keeps a payload sealed under another
DEK from opening under it. A party that knows a DEK but not the KEK, such as a
member removed from a team, whose DEKs a Team Key rewrap keeps
([Membership and rotation](#membership-and-rotation)), can seal another payload
under that DEK. That payload has another digest, so no DEK wrap of the object
opens next to it, at any version.

**Writing.** A device writes format 1 to a vault only while its format marker
says the vault is not migrated (below), and format 2 otherwise, including while
it fails closed. It seals a new object, or new content of an object, under a
fresh DEK: first the payload, then the DEK
wrap, bound to the payload's digest and to a version (next paragraph). A write
that changes the version or the KEK but not the content re-wraps the DEK from
the old binding to the new one and keeps the payload. The client records only a
version it bound: a store response that acknowledges a write at another version
is refused, as a relay integrity alert. A format-2 object file in
`vault/objects/` records, next to its two blobs, the version they are bound to.
The file is written whole before the ledger, so a write interrupted between
the two leaves a file whose version the ledger does not hold yet, and the vault
takes the version from the file. The tombstone flag travels only inside the
ciphertext, so the relay can tell a tombstone from a credential only by its
length (payloads are not padded).

**Which version is bound: the relay's, decided at the push.** Every copy a
relay stores is bound to the version that relay stores it at:

- A local write binds the object at the ledger's version of the object + 1, or
  1 for an object the ledger has never held (0 for an object that is never
  synced). That version is provisional: the file records it until a relay
  acknowledges a copy.
- A push presents the version after the object's floor at the relay vault it
  pushes to (the version that relay last acknowledged to this device,
  [Credential-Threat-Model.md](Credential-Threat-Model.md) control 8), over the
  floor as its base, and the copy it sends is bound to exactly that version.
  When the file records another version, the client re-binds the DEK wrap to
  the version it presents before the put and keeps the payload, as it does for
  a retry at the stored version + 1 after a `409`. Once the relay acknowledges
  the put at that version, the client writes the re-bound object to its file,
  then records the version in the ledger and as the floor. The file's version
  can thus drop to the presented one (the device wrote the object twice since
  the last acknowledgement), never below the acknowledged one.
- **The ledger never goes back.** A relay vault whose floor of the object is
  below the version the ledger acknowledged (one new to this device, one whose
  loss its user accepted, or one whose counter the ledger left behind while the
  vault synced with another relay) would store the push at a version the
  ledger already acknowledged, and genuine copies bound at the versions up to
  it can still exist: the relay kept them, restored them from a backup, or
  copied them from another relay. So the push first walks that relay's counter
  up: it stores the current copy at each version from the floor + 1 to the
  acknowledged one, each re-bound to its version, and raises only the floor.
  Then it pushes as above, above the acknowledged version, or stops there when
  nothing was written since. Every copy the walk stores carries the current
  content, the ledger never records a version below the acknowledged one, and
  the older copies end below the floor. A pass spends at most a fixed number
  of puts on walks (256 by default): a walk the budget cuts short keeps the
  floor it raised, is reported as pending, and goes on in the next pass, so
  the pass syncs its other objects. In format 1 a relay labels its copies as
  it likes and can push the ledger of an object far above any counter; that
  object then stays pending pass after pass, but no pass runs unbounded. A
  push conflict whose remote copy is below the acknowledged version is
  resolved on the content alone: a local copy that wins is stored above the
  acknowledged version in the same way, and a personal remote copy that wins
  is taken as a local write (sealed afresh) and stored above it too, so a
  personal remote copy's version never becomes the device's. A shared remote
  copy that wins is still installed as it came, at the relay's version, also
  below the acknowledged one: shared objects are in format 1 and only the
  team's refresher signs a copy, so the ledger of a shared object can still
  go back. That stays open with the shared wiring.
- A pull installs a copy at the version it opened under: the version the
  listing names (below).

So the version bound into a copy a relay holds is that relay's own label for
it, and a reader that binds the version the listing names opens it. Neither of
the two other readings works:

- _The ledger's version + 1 as the push's version._ The ledger's version counts
  the device's local writes (each adds 1) and, after a pass with another relay,
  follows that relay's counter. A relay stores a write only at its stored
  version + 1, so such a push is refused whenever the device wrote the object
  twice between two passes. And a base taken from the ledger can equal the
  version of a newer copy that another device stored on this relay while this
  device synced elsewhere, which the put would then overwrite without a
  conflict (control 8, "Switching back").
- _The floor + 1 as the version a write binds._ The vault writes an object with
  no relay in view: floors belong to the sync client, per configured relay
  vault, and a vault syncs with one relay, several or none. The version must be
  fixed before the DEK wrap is sealed, and the provisional one is right in the
  common case (one relay, one write between passes), where no re-bind runs.

A re-bind costs one unwrap and one wrap under the KEK, never the plaintext, and
binds nothing the copy did not carry: its payload, digest, object id, vault id
and tombstone flag stay. It needs the KEK (the UMK, or the Team Key of a shared
object), so a locked vault pushes only the copies already bound at the version
the push presents, and leaves the others to a pass of the unlocked vault. A
format-1 object binds no version, and is pushed as it is.

**Opening.** A reader builds the binding it expects from values it holds,
never from the object it is served:

- the vault id: its own, or the team's;
- the object id it asked for: the path of the fetch, or the entry of the
  listing it pulls from. The `id` field of the served object is not used, and
  an object whose `id` field differs from it is refused;
- the version. For an object it pulls, the version the listing names: the
  version the client checks against the object's floor and the ledger, and
  records once it installs the object. It installs a version only above the
  one the ledger holds. A fetch that serves another version than the listing
  named is refused, and so is a version 0, which no relay object has. A reader
  that fetches an object without a listing, to compare a copy and not to
  install it, takes the version of the fetch's answer, and refuses 0 and a
  version below the object's floor at that relay. A relay's versions count its
  own writes, so a reader compares a relay's version only with what that relay
  acknowledged (its floor), not with the ledger's version, which can be ahead of
  that relay's counter until a push walks it up (control 8). For an object in
  `vault/objects/`, the version its file records; a file that records a
  version below the one the ledger acknowledged for the object is an older
  copy, and is refused;
- the tombstone flag 0, and then 1.

The reader opens the DEK wrap and then the payload under that binding, and if
they do not open, tries once more with the flag 1. It refuses the object when
the payload's own `tombstone` field differs from the flag the object opened
under. A relabelled version, a ciphertext moved from another object or vault,
and a tombstone replayed at a later version open under neither flag. They fail
like any other decryption failure, and so does an object whose two blobs carry
different `FORMAT` bytes. An object whose two blobs are both in format 1 opens,
with the format-1 associated data, only on a device whose marker says the vault
is not migrated, and in the migration step; every other device refuses the
object unopened, as a format downgrade (below). A device installs a pulled object only once it has opened
under the relay's labels, so a device whose vault is locked installs nothing,
and pulls the object again once it is unlocked. For a refused object the
reader installs nothing and does not raise the object's floor. It keeps its
own copy and reports the object: a decryption failure as a relay integrity
alert, and a format-1 object as a format downgrade.

The kind of an object, personal or shared, is the kind the device holds it as.
The `kind` tag of the wire envelope is the relay's, and no key covers it, so a
copy tagged with the other kind (a shared copy of a personal object, or the
reverse) is refused unopened as a relay integrity alert: on a pull, in a push
conflict, and on a reader. A shared copy is installed only once its provenance
verifies against a team the device knows, which needs no unlock; a copy that
names a team the device does not know is deferred, as a personal copy is on a
locked vault: nothing is installed, and its floor is not raised.

**What the binding does not stop.** It makes the relay's labels authentic, not
fresh:

- The relay can withhold an object, or serve an older version under that
  version's own number. The version floor bounds how far back that reaches.
- Two sealed copies can exist for one version: the one the store accepted,
  and one a client sealed for the same version and the store refused with
  `409`. Both open at that version, so the relay can serve the refused one (a
  live write refused over a deletion brings the account back), and a device
  that installed one never pulls the other, since it skips a version it holds.
- The store takes a write at version 1 for an object it does not hold, and a
  relay that lost an object, or a relay new to the vault, starts its counter
  again there. A client stores an object below the version its ledger
  acknowledged only to walk the counter back up with the current content (the
  ledger never goes back, above), and installs nothing below it. The cost is a
  put per version walked, once, and a write another device stored there in
  between is kept only by its content, when it wins the conflict.
- The payload length is not hidden, so the relay can tell a deletion from a
  credential and withhold just the deletions.
- A device that has not migrated a vault opens format-1 objects, which bind
  nothing, so on that device the relay can still relabel them.
- The migration step below certifies the format-1 objects a device holds at
  rest when it runs, whatever the relay made of them before.

**The migration step.** A device migrates a vault only when its user runs the
migration step for that vault on that device. Nothing migrates a vault on
unlock, or on sight of a format-1 object. The client offers the step once its
user confirms that every device of the vault runs a release with format 2 (for
a team vault, every device of every member), and until then the vault behaves
as described under "A vault in both formats" below. The step writes the
vault's format marker in its running state, re-seals every format-1 object the
device holds in `vault/objects/`, and then replaces the marker with the
completed one. To re-seal an object it opens it with the format-1 associated
data and checks that the payload is this object's: an
`ah-registry-credential/v1` payload names its account and agent, and the object
id must be theirs. A payload that names another object is refused and left as
it is. The client seals the plaintext afresh under a fresh DEK, with the same
AEAD algorithm as the old payload, bound to the vault id, the object id, the
payload's tombstone flag and a version:

- an object the ledger holds is bound at the ledger's version + 1 and recorded
  as a write of that version, so the next sync pass pushes it over the relay's
  format-1 copy;
- an object the ledger does not hold (a session credential, a payment method)
  is bound at version 0 and stays out of the ledger, so it is never pushed;
- a handover object is two layers: its inner object, sealed under the UMK,
  carries the binding, at the version the handover object is written at, and
  its outer layer, sealed to one device's X25519 key, stays in the generic
  format. Only the device it is addressed to can open the outer layer, so the
  step leaves a format-1 handover object as it is, and the device that sent it
  writes it again in format 2 when it migrates.

The **format marker** records how far this device has migrated this vault. It
is a generic-format AEAD blob sealed under the UMK, whose associated data is
`"AH/vault/format-marker/v1" ‖ u64be(len(vault_id)) ‖ vault_id` and whose
plaintext is two bytes: `0x02`, the format the vault is migrated to, then
`0x00` while the step runs or `0x01` once it has completed. Each device keeps
its own markers, by vault id, in `vault/format-markers.json`, and never syncs
them, so the relay never holds one. Whatever replaces the UMK re-seals them
with the other blobs under it, and a revocation of a migrated vault writes the
completed marker of the new vault id before it re-seals the first object under
it.

The markers file is only ever replaced whole: written to a temporary file in
`vault/`, flushed to disk, and renamed over the old file, and the directory is
flushed after the rename. The running marker is durable before the step
re-seals its first object, and the step writes the completed marker only once
every object file it re-sealed and the ledger records of those objects are
durable. A markers file that exists and does not parse, or an entry that is not
a blob, counts as an invalid marker for every vault, never as no marker.

A device reads a vault's marker when it unlocks the vault, and the verdict
decides what it writes and accepts:

- **Not migrated**: no marker, and no object of the vault at rest that opens in
  format 2 under the version its file records. The device writes format 1, and
  opens both formats.
- **Migrating**: the running marker. The step was interrupted. The client
  offers to resume it, and until the step completes, the device writes format 2
  and opens a format-1 object only to re-seal it in the step.
- **Migrated**: the completed marker. The device writes format 2 only, and
  refuses every format-1 object, at rest or from the relay, as a **format
  downgrade**: it opens, re-seals and installs nothing, keeps what it holds,
  and alerts.
- **Missing** or **invalid**: no marker while an object of the vault at rest
  opens in format 2 under the version its file records, or a marker that does
  not open under the UMK and the vault id (altered, copied from another vault,
  or sealed under a UMK the vault no longer has), that holds another plaintext,
  or that the markers file cannot yield. The device fails closed: it treats the
  vault as migrated, refuses format-1 objects as format downgrades, and alerts
  that the marker is missing or invalid.

A `FORMAT` byte alone is no evidence. A blob that says format 2 and does not
open is not counted, so a planted blob cannot push a device into failing closed,
and deleting the marker does not bring format 1 back while the device holds a
format-2 object that opens. Once the step has completed, nothing re-seals a
format-1 object at rest unasked: not an unlock, not a sync, and not the step run
again on a device that fails closed, which refuses every format-1 object it
finds. Such an object was put there after the step, by an older release or from
a relay copy that a release without format 2 installed. Only an adoption (below)
takes one over, one object at a time, so neither an older release on the same
machine nor a relay that serves format-1 copies can get a format-1 object
certified. The step starts only on a vault that is not migrated, and resumes
only on its own running marker: a device that has migrated the vault, or fails
closed, never writes a running marker for it. Once the user of a device that
fails closed has seen the alert and adopted or deleted each format-1 object it
found, the client writes the completed marker again.

Each run of the step certifies the format-1 objects it finds at rest, so the
client names them before it starts and logs the user's confirmation. A release
without format 2 installs a pulled object without opening it, at the relay's
labels, so a format-1 object at rest can be an older version or a replayed
tombstone that the relay served before the step. The step binds it as it is, and
nothing can tell. A device that lost its marker and holds no format-2 object of
the vault that opens cannot tell the vault from one never migrated, and that
confirmation is then the only check. The step is idempotent: an object already
in format 2 is left byte-for-byte unchanged, and each ordinary open checks it,
so a resumed step re-seals only what is still in format 1. The step writes the
ledger once, after the files, so an interrupted run can leave an object
re-sealed and its write unrecorded: a file bound above the ledger's version for
the object. A resumed step records that write as the run would have, and leaves
the file as it is, so the next pass pushes the object.

**Adopting a format-1 object.** A format-1 object stays refused by every
device that has migrated the vault, or fails closed: an object that only the
relay still holds in format 1 (no device that held it at rest migrated it
before it was lost or revoked, or the vault was restored on a new device from
recovery material), and an object found at rest in format 1 after the step.
Its user can adopt it. The client opens the copy with the format-1 associated
data, checks it as the step does, binds it at the relay's version + 1 (for a
copy at rest, the ledger's version + 1) and pushes it. It asks first, naming
the object and the version, and logs each confirmation, because whoever put the
copy there chose both: the adopted copy can be an older version of the object
or a replayed tombstone, which nothing in format 1 tells apart. It does not
offer a copy below the object's version floor.

**A vault in both formats.** Until every device of a vault has run the step:

- A device with format 2 that has not migrated the vault writes format 1 and
  opens both formats. Once the relay presents a format-2 object of the vault
  that opens under the relay's labels, pulled or returned with a `409`, the
  device installs and pushes nothing more for that vault and asks its user to
  run the step. Installing the object would leave the device holding a format-2
  object without a marker, which fails closed. After the step it syncs as a
  migrated device.
- A device that has migrated the vault refuses a format-1 object it receives
  from the relay, pulled or returned with a `409`, as a format downgrade. It
  does not install, migrate or overwrite it, and does not raise the object's
  floor. It keeps its own copy and its own pending write until a device that
  holds the object at rest migrates it or its user adopts it. Accepting a
  format-1 object from the relay unasked would give the relay every attack
  above back, with any ciphertext the vault pushed before its migration.
- A device not yet upgraded installs a pulled format-2 object without opening
  it, as it installs every pulled object, in place of its own readable copy. It
  cannot open it, and reports the error it reports for any object it cannot
  open. The objects it writes are format 1, which every device that migrated
  the vault refuses. A step run before every device is upgraded therefore cuts
  those devices off from each object the migrated devices write, and their
  writes from the migrated devices, until they are upgraded and run the step
  themselves. This is why the step is explicit and asks first.
- The vault converges once every device runs format 2 and has run the step.

**A new device's first pass.** A device that joins a vault holds nothing of it:
no object at rest, no ledger entry, no floor and no format marker of its own
(markers are never synced). Without one, by the verdicts above it would not be
migrated, so a relay could serve it the format-1 copies it kept from before
the vault's step. They bind no label, so the relay would choose their
versions and ids again, could bring a deleted secret back, and the device's own
step would later certify them. What a new device trusts on its first pass is
therefore fixed:

- **Taken on first use: which objects the relay holds, and at which versions.**
  Nothing the device holds can contradict them. The version of each object it
  installs becomes its floor at that relay vault, and every later pass is
  checked against it (control 8). On this pass only, the relay can withhold an
  object or serve an older version under that version's own number.
- **Never taken on first use: the labels.** A format-2 object is installed only
  once it opens under the vault id, the object id the listing names and the
  version it names, as on every pass. The relay cannot relabel a copy, move it
  to another id or replay a tombstone at another version, on the first pass
  either. An object that does not open is refused and gets no floor.
- **The vault's format: from the enrollment grant first.** The approving
  device seals its own format for the vault into the grant
  (`EnrollmentGrant::format_marker`): one byte, format 1 on a vault it has not
  migrated and has not seen migrated elsewhere, and format 2 otherwise (a step
  running, a marker missing beside a format-2 object, a markers file it cannot
  read, or a format-2 copy that opened, which a relay cannot make, count as
  migrated), under the UMK, with a domain, the vault id and the joining
  device's id in the associated data. The relay that carries the grant can
  neither forge the marker nor move it into another device's grant or a grant
  of another vault.
  The joining device opens it once it has unwrapped the UMK. On format 2 a
  device that holds nothing of the vault writes the vault's completed marker
  as it joins, so its first pass installs each format-2 object that opens and
  refuses every format-1 copy as a format downgrade, whatever the relay
  serves. A host that enrolls again and keeps the objects it held, unmigrated,
  is not marked migrated, since its own unacknowledged writes are format 1 and
  only its step certifies them: it records the vault as migrated elsewhere, as
  a format-2 copy that opened would, and its sync pauses until its user runs
  the step, under the rule for such a device below. Held objects that came
  without their ledger (a vault copied without its sync state) cannot be told
  from what a relay fed the copy's source: each is recorded as relay content,
  and the step certifies none of them. A marker that does not
  open, or names no known format, refuses the grant. A grant without a marker
  (from an approving device of an earlier release, or one a relay stripped) is
  refused while `ENROLLMENT_FORMAT_MARKER_REQUIRED` is on. It is on by default,
  so that a stripped marker fails closed; whether it stays on is the owner's
  decision, still pending. Turning it off lets devices of earlier releases
  approve new devices again, and lets a relay that strips the marker fall back
  to the rule below.
- **Then, the vault's format from the objects that open, never from a missing
  marker.** A grant that names format 1 (its approving device had not migrated
  the vault, though another device may have) leaves the joining device not
  migrated. A pull on a device whose verdict is _not migrated_ and that holds no
  object at rest and no ledger entry (a new device, or one whose vault
  directory lost its objects and its marker) fetches every object the listing
  names before it installs any. If one of them is in format 2 and opens under
  its labels, a device of the vault has run the step. The new device holds
  nothing a step could certify, so it writes the vault's completed marker at
  once, without asking, and installs the pass as a migrated device: each
  format-2 object that opens, and no format-1 object (each is refused as a
  format downgrade, and its user can adopt it). If none does, it installs the
  pass as a device that has not migrated the vault (format 1 opens). A device
  that holds objects of the vault at rest keeps the rule above: on a format-2
  object it pauses and asks its user to run the step.
- **A device that saw the vault migrated elsewhere certifies only its own
  content.** A format-1 object that such a device holds in sync with a relay
  (no local write since a relay acknowledged it) may be what a relay fed it,
  since format 1 binds nothing: an older copy relabelled as the current one.
  So may an object whose only writes since a relay served it re-wrapped it (a
  UMK rotation on a revocation), sealed the same content again (a snapshot
  written back unchanged) or merged it with the device's own entry: a write
  no relay acknowledged is not the device's own content. The vault records
  which objects hold relay content (`vault/relay-content.json`, beside the
  ledger, never synced): a pull's install, and a seal of content taken from
  or merged with a relay's copy, enter an object, and a host that enrolls
  again over a held copy that came without its ledger enters every object it
  holds; only a seal of other content of the device's own removes it. Without
  a record that parses, every object a relay ever confirmed counts. The step
  leaves each such object in format 1, whether or not the ledger holds it,
  for the relay's format-2 copy, and certifies only the device's
  own content that no relay has acknowledged and the objects that never
  sync. Each pull fetches a left object again at any version from the one
  the relay acknowledged (also below an unacknowledged write of relay
  content, which the install then drops), and installs the relay's format-2
  copy once one opens under its labels; until then the device refuses the
  object.
- **A rollout race is expected, not an attack.** A device that has not
  migrated can write an object and have its format-1 copy acknowledged
  before a migrated device's step push of that object lands. The migrated
  device then refuses the relay's copy as a downgrade, and the writer's step
  leaves the object for the relay (it is in sync), so no device holds it in
  format 2 and both report a downgrade on each pass until one adopts it.
  Adoption (`envelope::adopt_object`) has no vault or `ah` command over it
  yet; it belongs with the command that runs the step.
- **Open.** A relay that withholds every format-2 object from the first pass
  of a device whose grant named format 1 (its approving device had not
  migrated the vault, but another device had) keeps the device in format 1,
  which binds nothing, until it serves one; the device's step would then
  certify what it installed meanwhile. The same holds for a device that holds
  objects and is never served a format-2 copy that opens: its user's step
  certifies what it holds. The marker binds the joining device, not the
  approval: when the user approves the same request again after the vault
  migrated, a relay that kept the grant of the first approval can deliver
  that grant, which names format 1. No device compares its floors or its
  marker with another device's.

> **Implementation status:** the format-2 primitives are implemented in
> `ah-vault-crypto`: `binding::ObjectBinding` and `binding::payload_digest` (the
> encodings above); `envelope::seal_object`, `open_object`,
> `rebind_object_dek`, `migrate_object` and `adopt_object`, with the refusals
> above (`CryptoError::LegacyFormat` for a format-1 object that opens,
> `FormatDowngrade` for one that the step meets on a vault whose marker is not
> running, `Decryption` for every other mismatch); the format marker
> (`vault_format::seal_format_marker` and `read_format_marker`, with the
> verdicts above, given the markers file's entry as `MarkerRecord` and the
> objects at rest as `ObjectAtRest`); and the `FORMAT` byte `0x02`
> (`aead::WireFormat`). Personal objects are wired in `ah-vault` and
> `ah-vault-sync-client`: a `SealedObject` file records the version it is bound
> at (`bound_version`); the vault id is `personal:` and the vault fingerprint;
> `vault/format-markers.json` holds the device's markers; the migration step is
> `Vault::migrate_to_format_2`; a write binds the ledger's version + 1; a push,
> also after a `409`, re-binds to the version it presents
> (`Vault::personal_copy_for_push`, `Vault::record_pushed_object`); a pull
> installs a copy only once it opened under the relay's labels
> (`Vault::open_pulled_object`, `Vault::install_pulled_object`), refuses a
> format-1 copy on a migrated vault as a downgrade, pauses a device that has
> not migrated, and takes a new device's format from its first pass
> (`Vault::take_relay_format_2`); a device that joins a vault takes its format
> from the marker its approving device sealed into the enrollment grant
> (`EnrollmentGrant::format_marker`, sealed by
> `Vault::approve_enrollment_grant`, honoured by `Vault::join_with_grant`, and
> a grant without one refused while `ENROLLMENT_FORMAT_MARKER_REQUIRED`); a step on a device that saw the vault
> migrated elsewhere leaves the objects in sync with a relay for the relay's
> format-2 copies (`FormatMigration::left_for_relay`,
> `Vault::objects_awaiting_relay_format_2`), and a resumed step records the writes an
> interrupted run left; a copy whose `kind` tag is not the kind the device
> holds the object as is refused; and `VaultSyncClient::read_object` and
> `read_listed_objects` read relay copies for a reader that does not install
> them. ☐ Not implemented: no `ah` command runs the migration step, so no vault
> is in format 2 yet and the relay can still relabel, move and replay every
> object (format 1);
> [the rest of the format-2 wiring](../issues/2026-12-10-vault-objects-are-sealed-and-synced-without-the-format-2-object-binding.org):
> `SharedObject` (team vaults), handover objects and their inner layer,
> adoption (`adopt_object`), and the readers of relay objects in `ah-cli`
> (`overlay_relay`, `fetch_vault_copy`), which do not go through the client's
> readers yet.

### Unlock Paths

The RUK can be produced by any of the following. Each is just an alternative
_wrapping of the UMK_, so a user may enroll several and any one unlocks the vault.

- **Passphrase + Secret Key (Two-Secret Key Derivation).** The passphrase is
  stretched with **Argon2id** (defaults ≥ 64 MiB memory, ≥ 3 iterations,
  parallelism 1, tuned to ≈ 1 s; parameters stored with the wrapped blob so they
  can be raised over time). It is combined (HKDF + XOR) with a high-entropy,
  client-generated **Secret Key** (≈ 128 bits, shown once in an "Emergency Kit").
  The server never sees the Secret Key, so even a full server breach cannot mount
  an offline guessing attack against the passphrase alone. This is the
  recommended baseline and the foundation for account recovery. Each device
  wraps the UMK under a passphrase of its own and changes it on its own,
  without rotating the UMK
  ([Credential-Automation.md § Changing the passphrase](Credential-Automation.md#changing-the-passphrase),
  CRED-AREQ12).
- **OS keystore (passwordless day-to-day).** The RUK (or a device-bound wrapping
  key) is stored in **macOS Keychain**, **Windows DPAPI / Credential Manager**,
  or **Linux Secret Service (libsecret) / kernel keyring**. The OS gates access
  to the logged-in user/session, so `ah` unlocks silently. Backed by the Rust
  `keyring` crate.
- **TPM 2.0 sealing (headless executors).** The wrapping key is sealed to the
  TPM; the sealed blob is useless off-host. Optionally PCR-bound to measured boot.
  Linux exposes this via kernel _trusted keys_; Rust via `tss-esapi`.
- **WebAuthn / passkey PRF.** The WebAuthn **PRF extension** (CTAP2
  `hmac-secret`) returns a deterministic 32-byte secret from a hardware
  authenticator for a given credential+salt. That secret is treated as IKM and
  run through HKDF (versioned `info`) to derive the wrapping key, so a passkey
  unlocks the vault. **Never the only path** (a lost passkey would be
  unrecoverable) — always co-enrolled with passphrase or a recovery key. Support
  is uneven across platforms, so it is an enhancement, not a hard dependency.
  **PRF output alone MUST never unlock the vault, because the vault RP ID
  (`vault.agent-harbor.com`) is itself an AH-served origin** — a compromised AH could
  serve JS from that very origin and legitimately request the PRF (RP-ID separation only
  blocks _sibling_ origins). The root unlock key is therefore a **two-factor
  combiner** `RUK = HKDF(PRF_output ‖ local_device_secret, …)` where `local_device_secret`
  is non-exportable and released **only by the pinned native verifier / externally-pinned
  IWA reference monitor / OS-bound measured client**, never requestable by any HTTPS web
  origin (including the vault RP). Where no such second factor is available on a
  platform, passkey-PRF unlock is disabled for operator-private BYOS there. In addition,
  the vault credential uses a **dedicated RP ID** and the unlock/post-unlock code runs
  only in a **non-replaceable client root** — a native/local app or a reference-monitor-
  gated IWA — **never in server-delivered AH-origin web code.** A WebAuthn relying-party script controls the
  `get()` extensions, so malicious/compromised AH-served JS could otherwise request the
  vault PRF (even during an unrelated ceremony such as a third-party authorization),
  read the derived key, exfiltrate it, and strip `prf` from the returned
  `clientExtensionResults` before submitting — a server trusting that unsigned object
  would never notice. RP-ID scoping prevents the web origins from requesting the vault
  PRF at all; any server check for extension non-use MUST parse the signed
  `authenticatorData`, not `clientExtensionResults`; and only a non-replaceable unlock
  root ensures the code that handles the unlocked key is not silently swappable. Domain-
  separated `salt`/`info` labels are not by themselves a boundary. See
  [Third-Party-Web-Integration.md](../platform/specs/Third-Party-Web-Integration.md)
  (Transport B PRF separation).
  **Passkey-PRF unlock is strictly device-bound and cannot bootstrap a new
  device.** Because the RUK combines the PRF output with a **non-exportable,
  per-device `local_device_secret`**, a freshly added device — even one using an
  iCloud/Google-synced passkey that reproduces the same PRF output — lacks the
  original device's `local_device_secret` and therefore cannot derive the RUK to
  unwrap a server-downloaded UMK. A new device is enrolled the same way as every
  other addition (see [Device Enrollment](#device-enrollment-and-trust)): an
  already-enrolled device wraps the UMK to the new device's keypair, **or** the
  user bootstraps from the portable **2SKD passphrase + Secret Key** or the
  **Emergency Recovery Key**. Passkey-PRF is a fast per-device unlock, never a
  cross-device recovery path.

  A passkey entry whose root unlock key is the PRF output alone
  (`PrfDerivation::SingleFactorV1`) does not meet this rule. Such a vault still
  unlocks, and `ah credentials unlock-method show` reports it **not
  operator-private**: `Operator-private: NO` followed by one line per defect
  (with `--json`, the `operator_private` and `operator_privacy_defects`
  members). The `local_native_operator_private` / "AH cannot exfiltrate"
  consent copy is never shown for it. `ah credentials unlock-method rotate
passkey` repairs it from a non-replaceable client root: it enrolls the
  two-factor wrap (`Vault::migrate_passkey_to_two_factor`), unlocks with it, and
  only then removes the single-factor wrap.

### Device Enrollment and Trust

A device joins by generating its own X25519/Ed25519 keypair locally and getting
the UMK wrapped to its public key:

- **First device** (vault creation): generates the UMK and identity keypairs,
  wraps the UMK under the chosen unlock path(s), uploads only ciphertext + public
  keys.
- **Additional device**: generates its keypair, uploads its public key, and
  requests enrollment. An **already-trusted device** wraps the UMK to the new
  device's public key, or the user bootstraps the new device from vault
  recovery material: the 2SKD passphrase and Secret Key, or the recovery key
  ([Recovery](#recovery)). A platform sign-in or a passkey is never such a path
  ([Unlock Paths](#unlock-paths)). To defend against a malicious server
  substituting a public key, the approving device displays a **fingerprint /
  verification phrase** for out-of-band comparison, and the inviter **signs**
  the new device key with their Ed25519 key. The ceremony is
  [Self-Hosted-Fleet.md §3.6.1](Self-Hosted-Fleet.md#361-enrolling-a-device-into-an-existing-vault-g2).
- **Device revocation** (`ah credentials device revoke` or `ah logout
--forget-device`): the platform drops that device's wrapped UMK and public
  keys, and the revoking device rotates the vault so that the revoked device,
  which may have cached the UMK, every personal DEK and the identity private
  keys, can decrypt nothing written afterwards and sign nothing accepted:
  - a new UMK, wrapped to the remaining devices and to every recovery path
    (recovery key, org escrow); the wraps of the old UMK are deleted;
  - every personal secret re-encrypted under a fresh DEK (re-wrapping the old
    DEK is not enough, since the revoked device may hold it);
  - new X25519 and Ed25519 identity keypairs, published as the user's keys, with
    each Team Key re-wrapped to the new public key;
  - `umk_epoch` advanced; the sync server refuses a write made under an older
    `umk_epoch`.

  Secrets the revoked device could read before revocation are already
  disclosed: they are marked `requires_upstream_rotation`, as for a removed team
  member (§ "Membership and rotation").

### Recovery

All recovery paths preserve zero-knowledge — none let the server decrypt:

- **Recovery key / Emergency Kit (baseline).** At vault creation the UMK is also
  wrapped under a separately stored high-entropy recovery key (pairs naturally
  with the 2SKD Secret Key).
- **Shamir social recovery (`… recovery shard`).** Split the recovery key into
  _n_ shares with threshold _k_ (Shamir Secret Sharing); shares are encrypted to
  trusted contacts' public keys. Any _k_ reconstruct; no single custodian learns
  anything.
- **Organizational escrow (opt-in policy).** For teams, the UMK may additionally
  be wrapped to an **org recovery public key** so an admin can re-grant access.
  This _changes the trust model_ (the admin becomes a decryption path) and is
  therefore opt-in per org policy and surfaced explicitly.

## Team Sharing Model

### Recipient wrapping with a Team Key

Each team has a random **Team Key**. A shared credential's DEK is wrapped to the
Team Key (O(1) per secret); the Team Key is wrapped to each member's X25519
public key (O(members), once per team). This collapses the naive
O(secrets × members) blow-up of wrapping every DEK to every member, and matches
Bitwarden's Organization Symmetric Key pattern (using X25519 sealed boxes rather
than RSA).

### Membership and rotation

- **Team membership drives the vault, never the reverse.** `team_members`
  ([Organizations-and-Teams.md](Organizations-and-Teams.md)) decides who may
  reach a team's resources; the vault's signed membership decides who holds the
  Team Key. The server cannot sign the second, so a change to `team_members`
  hands off to the vault:
  - _Added:_ the member can use the team's resources at once, and the team's
    shared credentials once a team admin's client signs the membership and wraps
    the Team Key to them (Add member below). Until then the vault reports the
    member as awaiting a key and admins' clients are prompted.
  - _Removed:_ the sync server refuses the member's access to the team's vault
    objects in the same transaction, and writes the team's
    `pending_team_key_rotation` tombstone, exactly as for an organization
    deprovision ([Enterprise-Control-Plane.md §2.1](../platform/specs/Enterprise-Control-Plane.md));
    the next admin's client removes them from the signed membership and runs
    Remove member below.
- **Add member.** An existing member's client fetches the new member's public key
  and wraps the Team Key to it. No ciphertext is re-encrypted.
- **Remove member.** The hard case. Stopping future wraps is trivial, but the
  removed member already saw any plaintext they had access to and may have cached
  ciphertext + their key. Removal therefore **rotates the Team Key** and re-wraps
  affected DEKs under the new Team Key. Re-wrapping does not take back a
  version the ex-member could already open with the old Team Key; it is
  **re-encryption** under a fresh DEK, and upstream rotation, that leave them
  nothing:
  - _Lazy re-encryption (default):_ mark affected secrets "must rotate"; rotate on
    next access/write, prioritizing high-value secrets.
  - _Eager / "panic" re-encryption:_ an admin action that rotates everything
    immediately.
  - **True revocation** of a credential the ex-member already read requires
    rotating the credential _at the upstream provider_. The vault flags this and
    can _drive_ it via [Refresh Automation](#credential-refresh-automation); it
    never pretends that re-wrapping alone revokes knowledge.
- **Versioning / epochs.** Every secret and every Team Key carries an epoch
  counter; ciphertext is tagged with its key version (à la Vault Transit's
  `vault:v1:` prefix) and a `min_decryption_version` lets retired versions be
  archived. Every new version of a shared secret is sealed under a fresh DEK
  wrapped to the team's current Team Key, and the sync server refuses a write
  of a team object tagged with an older Team Key epoch, as it refuses a write
  under an older `umk_epoch`, so nothing written after a removal is readable
  with the retired key. A client that cannot read a secret can still _rewrap_ it to a new key
  version without seeing plaintext, which is what enables unprivileged
  removal-rekeys.

### Authorized refresher, shared use

The requirement "one authorized user may refresh a credential; the whole team may
use it" is enforced cryptographically, not by ACL alone:

- **Read for all:** the secret's DEK is wrapped to the Team Key, so every current
  member decrypts.
- **Write restricted to the refresher:** when the designated refresher produces a
  new credential version, they **sign `(secret-id, version, ciphertext,
timestamp)` with their Ed25519 key** and re-wrap the new DEK to the Team Key.
  Members **verify the signature against the refresher's public key** before
  trusting/using the new value. Because sealed-box/recipient encryption provides no
  sender authentication, this signature is what proves provenance.
- **The refresher's public key MUST NOT be authenticated from server-authoritative
  metadata** — otherwise a malicious server simply declares an **attacker's** key as the
  authorized refresher, the attacker signs a forged credential (e.g. a rogue LLM API
  key), and members verifying against the server-supplied key accept it, defeating the
  whole provenance guarantee. Instead, **team membership, role assignments (including
  `authorized refresher`), and members' public keys are bound in a `team-membership`
  object signed by a team-admin key chain rooted in the team creator** (an offline/
  device-held admin key, not a server identity). Every member **verifies this admin
  signature chain to authenticate the refresher's public key** before trusting any
  credential-provenance signature. Admin-role changes are themselves signed links in the
  chain (with epoch + revocation), so the server can order and store the chain but never
  mint or alter membership/roles.
- **No rollback.** Each link of the chain binds the previous link's hash, its
  sequence number and the Team Key epoch. Every client persists, per team, the
  head of the chain it has verified, and refuses a chain that does not extend
  that head and a shared version wrapped under a Team Key epoch older than the
  highest it has accepted. A client's first head for a team is the link that
  admitted its user; a newly enrolled device takes its user's heads from the
  approving device's signed enrollment grant, never from the server. A server
  can withhold links, which delays a change until a client sees them, but
  cannot move a client back to an earlier membership or Team Key.
- **Server enforcement is advisory** (defense in depth + audit): the platform may
  reject writes from non-authorized identities, but the authoritative guarantees are the
  refresher signature and the admin-signed membership chain, neither of which it can
  forge.
- **Non-human members and sole holding.** ☐ (Planned, vault plan M19; approved
  2026-11-29 by operator (relayed by fm-mgr).) The chain can also enroll a member that
  is not a person: a service identity such as the connector broker service of
  [Third-Party-Web-Integration.md → Department SaaS connector hosts through the out-of-uid broker](../platform/specs/Third-Party-Web-Integration.md#department-saas-connector-hosts-through-the-out-of-uid-broker)
  (rules 4 and 6 there). An admin enrolls it by a signed link that records its kind
  (`broker_service`) and the deployment it serves, after approving its key by
  fingerprint as for a device; every place that lists the team's members lists it with
  that kind. A signed link can also name a member the **sole holder** and authorized
  refresher of one `secret-id`; the secret's DEK is then wrapped to that member alone.
  Every client refuses to load, refresh, share or re-wrap a secret whose sole holder is
  another member, and accepts its new versions only with that holder's signature,
  verified through the chain. Removing the member, or a new signed link withdrawing the
  sole-holder role, are ordinary chain links with their epoch.

`ah credentials share <account> --team <team> --refresher <member>` sets the
authorized refresher; omitting `--refresher` defaults it to the sharer.
A rotating (single-holder) login is never shared: `share` refuses it with
`single_holder_login_not_distributed`, because the authorized refresher restricts who signs
a new version, not who refreshes the login, and the agent each member runs refreshes it
itself, so two members invalidate each other (decision Q61 of
[Remote-LLM-Proxy.md](Remote-LLM-Proxy.md#decisions)). A team shares a long-lived token or
an API key.

## Sync Protocol

The platform exposes a **vault-sync** service (new `ah-vault-sync` crate in the
platform submodule, mounted under `/api/v1/vault/`). It is a blind,
content-addressed store of immutable encrypted objects plus a small mutable
membership/device metadata layer.

- **Objects** (opaque ciphertext, server cannot read): sealed credential objects,
  wrapped DEKs, wrapped Team Keys, wrapped UMKs (per device/unlock/recovery),
  signatures, commitment tags.
- **Metadata** (server-readable): key epochs, object versions, ACL hints, audit log —
  the server may **order and store** these but they are advisory. A client never
  takes an object's version or id from the server alone: both are bound into the
  object ([Object binding](#object-binding)), and an object that does not open
  under the id the client asked for and the version it is listed at is
  refused. **Security-authoritative
  bindings are NOT server-authoritative:** user ↔ device ↔ team membership, role
  assignments (incl. `authorized refresher`), and members' public keys live in a
  **team-admin-signed `team-membership` object** (signature chain rooted in the team
  creator's device-held admin key). Clients authenticate every public key and role from
  that signed chain, never from a server assertion — so a compromised server cannot
  inject an attacker key/role. The server stores the chain blindly and enforces only
  optimistic-concurrency ordering.
- **Ordering & conflict resolution.** Each object has a monotonically
  increasing version, and the server orders writes by nothing else: a write is
  a compare-and-set on the version it read, and a stale-version write is refused
  with `409` ([Hosted vault storage](#hosted-vault-storage)). The server never
  compares freshness, which lives inside the encrypted payload it cannot read,
  and never uses `mtime` or its own clock. The client whose write was refused
  fetches the stored copy, decrypts both, and decides which one wins by the
  freshness and deletion-tombstone rules of
  [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md#registry--vault-bridge-and-cross-executor-sync)
  (`ah_vault_sync_client::resolve`): it installs the stored copy, or writes its
  own at the next version, re-wrapping its DEK under that version's binding
  ([Object binding](#object-binding)). A stored copy that does not open under
  its binding, or that a device that migrated the vault receives in format 1,
  is neither installed nor overwritten.
  A new version of a shared credential carries the
  authorized refresher's signature
  ([Authorized refresher, shared use](#authorized-refresher-shared-use)), which every member verifies against
  the admin-signed membership chain before accepting it.
- **Relay integrity.** The server orders the versions, and the client does not
  take its word for them: the version the server acknowledged for an object is
  a floor, kept on each device per configured server and vault (never per
  token claim). An object the server presents below its floor, or no longer
  holds, is refused with an alert, and a pass whose token names another org or
  user than the one recorded is refused whole; a push presents the version
  this server last acknowledged as its base, so a stale one goes through the
  conflict resolution above
  ([Credential-Threat-Model.md control 8](Credential-Threat-Model.md#3-controls-the-product-provides-or-must-provide)).
- **Transport.** `ah-rest-client` with `AuthMethod::Bearer`; sync runs on `ah
login`, on demand via `ah credentials sync`, and on a background interval in the
  daemon. SSE pushes invalidations so executors pick up refreshed tokens promptly.
- **Audit.** Reuses the `auth_success`/`auth_failure` audit machinery already in
  `ah-rest-server`, extended with vault-metadata events (device enrolled/revoked,
  member added/removed, secret version rewrapped, refresher write). Contents are
  never logged; only attributable metadata.

### Hosted vault storage

The vault-sync server stores four kinds of records: devices (per-device
wrapped UMKs and public keys), objects (versioned ciphertext), team
directory entries (the members and refresher of a sharing team) and team
objects (the versioned ciphertext shared with a team). Each record
has exactly one of the two owner kinds this spec defines: **a user** (the
personal vault) or **an organization** (a vault inside an org, whose team
directory belongs to a team in that org). The bearer token selects the vault:
a token with no organization claim reaches the caller's personal vault, a
token scoped to an organization reaches that organization's vault.

**Storage.** Each kind of
record is stored in **two relation families**, split by owner kind, and no row
has a NULL owner:

| Record            | Personal vault, keyed by `user_id`                                | Organization vault, `org_id NOT NULL`                                |
| ----------------- | ----------------------------------------------------------------- | -------------------------------------------------------------------- |
| devices           | `user_vault_devices`, unique `(user_id, device_id)`               | `vault_devices`, unique `(org_id, user_id, device_id)`               |
| objects           | `user_vault_objects`, unique `(user_id, object_id)`               | `vault_objects`, unique `(org_id, user_id, object_id)`               |
| directory entries | `user_vault_team_members`, unique `(user_id, team_id, member_id)` | `vault_team_members`, unique `(org_id, user_id, team_id, member_id)` |
| team objects      | none: a team belongs to an organization                           | `vault_team_objects`, unique `(org_id, team_id, object_id)`          |

- **Personal relations** carry no organization column. In hosted mode they
  are under forced row-level security with the platform's user scope (the
  `ah_user_isolation` policy, `user_id = current_user_id()`, the platform's
  `ScopeKind::User` predicate), and every read and write runs in a transaction
  signed for the authenticated user. A personal directory is its user's own:
  it lists, and the advisory refresher check consults, only the entries that
  user published.
- **Organization relations** carry a non-null `org_id` and are under the
  standard forced tenant floor; every access runs in a transaction signed for
  the organization and the user (platform `security::begin_org_user_tx`
  semantics). Devices and objects belong to one user inside the organization:
  a RESTRICTIVE policy on the request role requires the signed user to own
  every device and object row a request reads or writes, and every directory
  entry it writes. The team directory itself is readable by the whole
  organization, as the membership chain requires.
- **Team objects** hold the credentials shared with a team, whose DEKs are
  wrapped to the Team Key ([Team Sharing Model](#team-sharing-model)). They
  belong to the team, not to the user who wrote them: a RESTRICTIVE policy lets
  a request read or write a team object only while the signed user is an active
  member of its team in `team_members`
  ([Membership and rotation](#membership-and-rotation)), so every current member
  pulls the shared ciphertext and a removed member pulls nothing. Which member
  may write a new version is the authorized refresher's signature, checked by
  every member's client; the server's refresher check on a write is advisory
  ([Authorized refresher, shared use](#authorized-refresher-shared-use)).
- The request role holds SELECT and INSERT on all seven relations, plus UPDATE
  of the columns a write rewrites (an object's `version`, `ciphertext` and
  `updated_at`; a directory entry's two keys, `is_refresher` and
  `updated_at`). No principal holds DELETE or TRUNCATE, and no worker holds
  anything: nothing hosted deletes a vault row, and no background path reads
  one.

Each relation family is an ordinary entry in the
[tenant isolation registry](Hosted-Tenant-Isolation.md#registry): the
organization relations as class R, the personal relations as class S
([User-scoped relations](Hosted-Tenant-Isolation.md#user-scoped-relations)).
`ah-migrate` converges their posture and the real-hosted `ah-rest-server` boot
refuses to start when it drifts.

**Request transaction.** `ah-vault-sync` runs each request in one transaction
signed for its scope (`begin_vault_tx`). For an organization token the
membership guard runs first, inside that transaction: the caller needs an
**active** membership in an **active** organization, so a removed member's
unexpired token is refused (`403`). Each audit row commits with the request's
transaction
([Audit in the request transaction](Hosted-Tenant-Isolation.md#audit-in-the-request-transaction)):
an organization-vault event's `audit_events` row is inserted inside it, and a
personal-vault event, whose row belongs to the platform's system tenant (an
enforcement gap recorded in
[Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#enforcement-gaps)), is
inserted there as an audit intent and delivered after the commit. A vault
write whose audit row or intent cannot be inserted rolls back. A
replacement of an object is a compare-and-set on the version the request read,
so a concurrent writer is a `409`, never a silent overwrite. The crate cannot
depend on `ah-platform-api`, which mounts its router, so it receives the
platform's signer through its `VaultTransactionContext` trait; a SQLite
deployment uses `SqliteVaultContext`, which refuses to run a PostgreSQL
transaction unsigned.

**Migration.** `20261004000001_vault_storage_split` (both backends) moved every
personal (NULL-org) row of the original relations into the personal family
with its id and content, made the original relations' `org_id` NOT NULL, and
gave the directory a key that includes `org_id`. Its down migration restores
the old shape, and on a converged database the pre-split posture (no row
security), refusing while one user has published the same team member twice,
in two organizations or in an organization and the personal vault, which the
old key `(user_id, team_id, member_id)` cannot hold.

The cryptographic guarantees above do not depend on this storage: the server
stays blind to ciphertext, and membership authority stays in the admin-signed
chain. Database isolation is defense in depth for the metadata the server can
read.

## Credential Refresh Automation

Every third-party agent has a different login/refresh procedure; the vault models
each as a **refresh adapter** and reuses the existing automation stack rather than
inventing a parallel one.

### Refresh adapters

A refresh adapter is a per-agent script that drives a provider login to mint a new
credential, building on:

- The **`ah browser` / `ah desktop`** automation surfaces and the AMPA
  `Primitive` trait (`navigate`, `type_with_cadence`, `click_with_motion`,
  `evaluate_json`, `screenshot`) from
  [UI-Automation-Adapter-Authoring.md](UI-Automation-Adapter-Authoring.md).
- **Agent browser profiles** ([Agent-Browser-Profiles.md](Agent-Browsers/Agent-Browser-Profiles.md))
  for authenticated origin/session state.
- The existing **`ah credentials reauth --method web`** flow
  ([Credentials-Management.md](Credentials-Management.md#ah-credentials-reauth))
  — the "first version" of this automation — generalized into the adapter
  interface for Codex/ChatGPT, Claude, Cursor, Gemini, etc.

After a successful refresh, the adapter writes the new credential through the
normal registry path; if the account is shared, the authorized refresher's client
signs and re-wraps it (see [Authorized refresher](#authorized-refresher-shared-use)),
and sync propagates it to all members.

### Local vs. remote refresh

The _automation script is identical_ in both cases; only the display/host differs:

- **Local refresh** (`ah credentials refresh <account>`): runs on the user's own
  machine in the bound browser profile; the refreshed credential is signed and
  pushed to the vault.
- **Remote refresh** (`ah credentials refresh <account> --remote --executor <id>`):
  the browser runs on the executor; the user drives it interactively through the
  **WebUI remote desktop** (RustDesk on macOS/Windows, wayvnc/CDP screencast on
  Linux — see [Computer-Use](Computer-Use/Computer-Use.md)). Useful when the
  credential must be minted from the executor's network identity, or when the
  authorized refresher is not at the executor.

Only a credential's **authorized refresher** may produce a new signed version;
other members can _use_ the result. Permission is enforced by the signature
requirement, so a remote-desktop operator who is not the refresher cannot mint an
accepted credential.

### Two-factor / authenticator services in the automation API

Refresh flows routinely hit a second factor. Rather than only escalating to a
human via the existing `requestHumanAttention` bridge, 2FA is modeled as a
**pluggable authenticator service** in the automation API, so competing
implementations with different security properties can be swapped:

```rust
/// A source of second-factor responses available to an automation session.
/// Multiple implementations may be registered; selection is policy-driven.
#[async_trait]
pub trait AuthenticatorService: Send + Sync {
    /// What kinds of challenges this provider can satisfy.
    fn capabilities(&self) -> &[FactorKind]; // Totp | WebAuthn | PushApproval | RecoveryCode | Sms

    /// Produce a response to a challenge (e.g., a TOTP code, a WebAuthn
    /// assertion). Returns an opaque, single-use credential plus provenance.
    async fn satisfy(&self, challenge: &FactorChallenge)
        -> Result<FactorResponse, AuthenticatorError>;
}
```

Reference implementations, in increasing trust/automation:

- **`HumanAttentionAuthenticator`** — wraps the existing `requestHumanAttention`
  bridge (`kind: 'two_factor'`, structured `response_schema`); a human supplies
  the code/approval. Highest assurance, lowest automation.
- **`TotpVaultAuthenticator`** — computes TOTP codes from a seed stored in the
  vault as a high-tier secret (RFC 6238). Fully automatic; see the
  factor-co-location trade-off below.
- **`WebAuthnVaultAuthenticator`** — performs a WebAuthn assertion using a
  passkey held by the vault / a hardware token attached to the executor.

**Factor-co-location trade-off (documented honestly).** Storing the password _and_
its TOTP seed (or passkey) in the same automated vault collapses MFA's
factor-separation: a single container compromise yields both. Because unattended
refresh sometimes _requires_ the agent to present the second factor, the design
mitigates rather than forbids: 2FA seeds live in a **separate, stricter-tier
collection** with tighter recipient sets; the system **prefers short-lived scoped
provider tokens / OAuth refresh tokens** over storing a root TOTP seed where
possible; the 2FA collection's unlock can be **bound to a hardware path
(TPM/passkey)** so seeds only decrypt on an attested executor; and **every 2FA
decryption is audited**.

## Decryption Configuration

The unlock method is per-device and reconfigurable (`ah credentials unlock-method
set <method>`), independent of how secrets are stored:

| Mode                 | Behavior                                            | Backend                                    |
| -------------------- | --------------------------------------------------- | ------------------------------------------ |
| `auto` (recommended) | Pick the strongest available backend                | passkey > OS keystore > TPM > password     |
| `password`           | Prompt for passphrase (+ Secret Key on new devices) | Argon2id 2SKD, native                      |
| `os-keychain`        | Passwordless; OS gates access                       | Keychain / DPAPI / Secret Service          |
| `tpm`                | Passwordless on attested host                       | TPM 2.0 sealing                            |
| `passkey`            | Hardware authenticator unlock                       | WebAuthn PRF (co-enrolled with a fallback) |

"Native vs. system service" is exactly this backend choice: `password`/`tpm` are
AH-native handling of the unlock secret, while `os-keychain` delegates custody to
the platform's secret service. Once `os-keychain` is enrolled, every command that
opens the vault unlocks it from the keystore without prompting, unless a passphrase
is supplied explicitly or the preferred method is `password` (see
[CLI/credentials.md](CLI/credentials.md#ah-credentials-unlock--lock)).
`ah credentials unlock [--remember <duration>]`
caches the unlocked key in memory (and optionally the session keystore) for a
bounded period; `ah credentials lock` and `ah logout` drop it.

## Storage Layout and Configuration

Local layout extends the existing `credentials/` tree
([Credentials-Management.md](Credentials-Management.md#storage-structure)):

```
{config-dir}/credentials/
├── accounts.toml              # existing registry (unchanged shape)
├── keys/{account}/{agent}.json|.enc
├── vault/
│   ├── identity/              # this device's wrapped X25519/Ed25519 keys
│   ├── objects/               # synced sealed credential objects (ciphertext)
│   ├── wrapped/               # wrapped DEKs / Team Keys / UMK-for-this-device
│   ├── teams/<team>/          # team membership + wrapped Team Key (ciphertext)
│   └── sync-state.toml        # object versions, epochs, last-sync cursor
└── temp/
```

New config keys (under the standard [Configuration](Configuration.md)
hierarchy) include the selected `unlock-method`, the platform `--server`
binding, the device id/name, and the background sync interval. Secret material is
never written in plaintext to config; only wrapped blobs and non-secret metadata.

<a id="voice-profiles"></a>

### Voice profiles

☐ Planned (Manager naming decision MN-Q7, approved 2026-11-03 by Zahary
Karadjov;
[Voice-Activation.md → Voice enrollment](Voice-Activation.md#voice-enrollment)).

A voice profile is the speaker embedding built when the user enrolls their
voice for always-on wake verification, together with the verification
threshold calibrated from the user's own takes. It is biometric data, so it is
kept and synced like a credential:

- **Sealed per object.** The profile is one vault object with its own DEK,
  wrapped under the user's UMK ([Key hierarchy](#key-hierarchy)). The relay
  stores ciphertext and cannot tell it from a credential object. It is a
  personal object: it is never wrapped to a Team Key or shared with a team.
- **Synced to the user's devices.** Sync carries it to every device of the
  user's vault, so a profile enrolled on one computer verifies the user on the
  others. Its `last_refresh` is the enrollment time, so a
  re-enrollment on any device replaces the older profile.
- **Deletion.** Deleting the profile (from the onboarding step or Settings →
  Voice) replaces the object with a deletion tombstone, as deleting an account
  does
  ([Credential-Minting-and-Sync.md → Deleting an account across devices](Credential-Minting-and-Sync.md#deleting-an-account-across-devices)),
  so no device brings it back.
- **Not signed in.** Without a platform session the profile stays in this
  computer's credential store, stored as a local credential is under the
  `credentials.storage` setting, and is sealed into the vault at the next
  sign-in.
- **Use.** Only the always-on listener on the user's own devices unseals it,
  to compare a wake's speaker embedding with it. It is never sent to an agent,
  a Manager turn or a transcription provider.

## WebUI Door Gate and App-Brokered Access

> **Status:** ☐ Proposed. Serves [PLCS-AREQ1](#plcs-areq1-an-unauthenticated-webui-session-sees-no-internal-page)
> and [PLCS-AREQ2](#plcs-areq2-even-the-local-webui-is-reachable-only-through-the-app-by-default).
> Nothing below is implemented unless marked ✓. Decisions awaiting the operator
> are collected in [Open design choices](#open-design-choices-for-the-operator).
> User-facing behavior: [WebUI-PRD.md § Sign-in Gate](WebUI-PRD.md#sign-in-gate-and-unauthenticated-behavior).

### Current behavior (investigated 2026-10-30)

What the code does today, with the cause of the leak.

| #   | Fact                                                                                                                                                                                                                                                                                                                                                                                             | Where                                                                                                                                                                                                                     |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| C1  | The local daemon serves the CSR WebUI bundle as a fallback after the API routes. Any path that is not a file, not `api/` and has no static-asset extension returns `index.html` (a missing `.js` or `.map` gets `404`), so every portal route URL returns the full app shell to anyone who can reach the port.                                                                                   | `crates/ah-rest-server/src/webui_assets.rs:112-140` (embedded), `:145-170` (`AH_WEBUI_DIR`)                                                                                                                               |
| C2  | The only server-side page gate in front of that router is `hosted_webui_access_middleware`, and it returns `next.run(req)` at once unless the hosted platform is enabled (`platform.enabled`). In local mode no navigation is ever redirected. Its hosted branch already does what PLCS-AREQ1 asks (redirect for page loads, JSON `401` otherwise).                                              | `crates/ah-rest-server/src/server.rs:3072-3090` (mount), `crates/ah-rest-server/src/handlers/hosted_platform.rs:213-222` (early return), `:229-282` (hosted branch)                                                       |
| C3  | The browser decides "auth required" from capabilities. `isHostedAuthEnabled` is `auth === true && mode !== 'local'`, the default capabilities are local with `auth: false`, and `authenticated()` is `true` whenever auth is not required. In local mode the gate therefore renders its children for everyone.                                                                                   | `webui/app/src/contexts/PlatformContext.tsx:243-250`, `:352-354`, `:451-453`                                                                                                                                              |
| C4  | `/portal` wraps every portal page in `HostedAuthGate`, a client component. With auth not required it shows the children immediately.                                                                                                                                                                                                                                                             | `webui/app/src/routes/portal.tsx:47`, `webui/app/src/components/platform/HostedAuthGate.tsx:64-72,89-99`                                                                                                                  |
| C5  | The redirect to sign-in is disabled outside hosted auth: a `401` never navigates a local viewer, because local mode has no sign-in page (`/auth/login` renders an upgrade panel there).                                                                                                                                                                                                          | `webui/app/src/lib/auth-redirect.ts:45-61`, `webui/app/src/contexts/PlatformContext.tsx:428`                                                                                                                              |
| C6  | **Cause of the account-limits leak.** The page loads its data after mounting. The daemon's data endpoint answers `401 data-auth-required` to a caller without a UI credential, and the page handles that itself: it sets status `sign-in` and renders "Sign in to see your account limits" inside the already-rendered portal layout. The check is client-only; no route guard or loader exists. | `webui/app/src/pages/account-limits/account-limits-page-vm.ts` (`reload`'s catch), `AccountLimitsPageView.tsx` (notice), `webui/app/src/lib/chat-history-access.ts:32-36,23` (`isSignInRequiredError`, `SIGN_IN_COMMAND`) |
| C7  | The data endpoints themselves are already closed: `/api/v1/chat-history/*`, `/api/v1/account-limits/*`, and reads of `/api/v1/credentials/*` never take the unauthenticated tenant-zero path. The leak is the page, not the data. But every other REST route still does on a single-user daemon.                                                                                                 | `crates/ah-rest-server/src/data_auth.rs:6-27` (module doc), `:278-309` (`data_endpoint_sources`)                                                                                                                          |
| C8  | A UI credential is a WebUI cookie or a GUI token, minted only over the control socket. The cookie is `HttpOnly; SameSite=Strict; Path=/`, set by the one-time exchange `GET /api/v1/auth/ui-login?code=` (code TTL 120 s, session TTL 12 h, secrets kept as SHA-256 digests, a restart signs everyone out).                                                                                      | `crates/ah-rest-server/src/data_auth.rs:82-94,405-500,1360-1380`; route at `crates/ah-rest-server/src/server.rs:2725`                                                                                                     |
| C9  | The control socket mints only for an attested peer: unsandboxed, and on macOS signed like the daemon. Linux has no signature check, and Windows cannot attest a pipe peer at all (the pipe's owner-only access is the boundary). So any unsandboxed same-user process on Linux or Windows can mint a UI credential.                                                                              | `crates/ah-server/src/rpc/server.rs:596-630`                                                                                                                                                                              |
| C10 | `ah webui --open` mints a login code and opens it through an owner-only redirect file (`<meta name="referrer" content="no-referrer">`). If minting fails it **opens the WebUI signed out** with a warning, a silent downgrade.                                                                                                                                                                   | `crates/ah-cli/src/webui.rs:88-102` (fallback at `:91-97`), `:113-121`, `:272-330`                                                                                                                                        |
| C11 | The Electron window gets a connection-bound GUI token from `ah webui --gui-token` and attaches it as `Authorization: AhUiToken` to the daemon's **data-endpoint paths only**, never to page page loads or assets, so the token never reaches the renderer.                                                                                                                                       | `electron-app/src/main/daemon-ui-token.ts:1-60` (header comment and `DATA_ENDPOINT_PATH_PREFIXES`)                                                                                                                        |
| C12 | CORS allows `http://localhost:3000` and `http://127.0.0.1:3000` by default, and any origin when `enable_cors` is set. No `Host` header allow-list exists on the local path (the only `Host` handling is hosted-origin classification and WebAuthn RP derivation). Cookie requests are judged same-origin by `Sec-Fetch-Site` only when the header is present.                                    | `crates/ah-rest-server/src/server.rs:823-841`, `crates/ah-rest-server/src/config.rs:412,1162`, `crates/ah-rest-server/src/data_auth.rs:619-635`                                                                           |
| C13 | The request trace span records method and path, never the query, so a login code does not reach the log. Audit events `ui_login` and `ui_login_failure` carry no secret.                                                                                                                                                                                                                         | `crates/ah-rest-server/src/server.rs:807-820`, `crates/ah-rest-server/src/data_auth.rs:1388,1394`                                                                                                                         |
| C14 | A keystore abstraction exists: `keyring_core` entries under a service name, `install_native_keystore` (macOS login keychain, Windows Credential Manager, Linux Secret Service only when built with the `vault-os-keychain` feature, else `BackendUnavailable`), `os_keychain_available` probe, and an in-process mock store for tests. `ah-macos-keychain` adds a trusted-application ACL.       | `crates/ah-vault/src/unlock.rs:237-296` (probe), `:306-385` (install, mock), `:400-446` (entry); `crates/ah-macos-keychain/src/lib.rs:1-30`; `crates/ah-vault/Cargo.toml:35-93`                                           |
| C15 | The key-custody spec records that the macOS Keychain binds an item to the app, while Windows Credential Manager/DPAPI and the Linux Secret Service do not (any same-user process can read once unlocked); a Linux broker prototype measured the gap.                                                                                                                                             | [Sensitive-Store-Key-Custody.md § Local custody](Sensitive-Store-Key-Custody.md#local-custody-per-os-app-binding)                                                                                                         |

Net: in local mode the page shell and every route's code is served to anyone,
the client decides it should render, and a page that gets a `401` explains
itself inside the shell. Hosted mode already has a server-side door
(C2); local mode has none.

### Door gate

**Rule.** A server-side layer in front of the WebUI router, and in front of
every `/api/v1` route that is not on the public list, decides each request from
its credential before any handler, router fallback or static file runs.
Authentication precedes routing, so an unauthenticated probe cannot even learn
which paths exist. The browser-side guard stays as defense in depth and is
never the control. Serves: PLCS-AREQ1.

**The public surface** is closed and exact. Nothing else is reachable without a
credential in `app-brokered` mode.

| Public item                                                       | Why                                                                                                             | Constraint                                                                                                                                                                                             |
| ----------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `GET /auth/sign-in`                                               | The sign-in page.                                                                                               | Built from its own minimal entry (see below); contains no internal route name, nav item, or data.                                                                                                      |
| Sign-in assets                                                    | The script, style, logo and icon that page needs.                                                               | An explicit build-time manifest (`signin-assets.json`); not "every `.js`" (the hosted list allows any `.js`, `hosted_platform.rs:1517-1550`).                                                          |
| `GET /healthz`                                                    | Liveness.                                                                                                       | Constant body, no version, no counts. `/readyz` and `/version` (`server.rs:896-898`) are gated.                                                                                                        |
| `GET /api/v1/auth/status`                                         | Tells the sign-in page which access mode applies (`app-brokered` or `link`) and whether the store is available. | New. Returns only `{access, store: "ok" or a failure code}`. `GET /api/v1/platform/capabilities` is gated; its `401` already makes the client assume auth is required (`PlatformContext.tsx:286-306`). |
| `GET /api/v1/auth/app-challenge`, `POST /api/v1/auth/app-session` | The app-brokered exchange.                                                                                      | New. Reveal nothing without a valid proof; rate limited; Host and Origin checked like every request.                                                                                                   |
| `GET /api/v1/auth/ui-login`                                       | The link exchange.                                                                                              | Present only in `link` mode; `404` otherwise.                                                                                                                                                          |

**Gate matrix.** "Today" is local mode, no credential.

| Surface                                                    | Today (local, unauthenticated)                                    | Required without a valid credential                                                                                                                                      |
| ---------------------------------------------------------- | ----------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Document navigation to any non-public path                 | `200` app shell (C1); the page renders (C3, C4)                   | `303` to `/auth/sign-in?return_to=<safe path>`; no shell, no body                                                                                                        |
| Unknown path that is a navigation                          | `200` app shell (SPA fallback)                                    | Same `303`; authentication runs before the `404`                                                                                                                         |
| Non-sign-in JS/CSS chunks, source maps, images             | `200` to anyone                                                   | `401` with an empty body; never `200`                                                                                                                                    |
| Data and action endpoints (`/api/v1/*`)                    | data endpoints `401` (C7); all other routes served as tenant zero | `401` problem document (`data-auth-required`); never data, never a redirect                                                                                              |
| SSE streams (account limits, tasks, sessions)              | data streams `401`; others open                                   | `401` before the stream opens; an open stream is closed at revocation or expiry                                                                                          |
| WebSocket upgrades (terminal, remote desktop, noVNC proxy) | `server.rs:3060` uses tenant middleware only                      | Refused with `401` before the upgrade completes; `Origin` must match the Host allow-list (no cross-site WebSocket hijacking); a connected socket is closed at revocation |
| Embedded login surfaces of an interactive login request    | Served under the same ungated routes                              | Same credential as every other route; no bypass for "embedded" content                                                                                                   |
| Error pages (`404`, `405`, `500`, panics, rejected bodies) | `404` names the missing path; SPA fallback hides unknown routes   | Authentication runs first, so an unauthenticated caller sees only the `303` or the uniform `401`; an error body never echoes a path, route name or internal detail       |
| `OPTIONS` preflight, `HEAD`, other methods                 | CORS layer answers preflight for the `localhost:3000` origins     | Same gate; a preflight from a foreign origin gets no `Access-Control-Allow-Origin`; `HEAD` is gated like `GET`                                                           |
| Second loopback port (session listener)                    | Token-only, serves no WebUI (`data_auth.rs:29-32`)                | Unchanged; the test enumerates it and asserts it serves no page, asset or WebUI route                                                                                    |
| `/openapi.json`, `/readyz`, `/version`                     | Open (`server.rs:896-899`)                                        | Gated: they disclose routes and versions                                                                                                                                 |
| Authenticated but wrong role                               | Hosted: explanatory panel                                         | Unchanged (`HostedAuthGate` `requireAdmin`); this spec adds no role model                                                                                                |

**Redirect and return-to.** The sign-in redirect carries `return_to` as a path
only: it must start with a single `/`, contain no `//` prefix, backslash,
scheme, control character or `@`, be at most 512 bytes, and is percent-decoded
once before these checks (`/%2f`, `/%5c` and a double-encoded slash are refused), and name a path the
router knows after sign-in. The query and fragment of the original request are
dropped when they could carry a secret (any `code`, `token`, `key` or `secret`
parameter) and kept otherwise. It is validated again on use, so a forged
`return_to` redirects to `/`. The hosted path signs its target
(`hosted_return_target`, `hosted_platform.rs:270-282`); the local path may use
the validated path alone because it never leaves the origin.

**Holding for every way in.**

- Direct URL and deep link: the first request is the one the gate sees; the
  answer is the redirect, so there is nothing to render and nothing to hide.
- Expired or revoked session: the daemon answers `401` to the next request. The
  browser then clears the application's DOM before it navigates
  (`location.replace` to sign-in), so a stale page does not stay readable under
  the redirect.
- Back button: every gated response (page and data) carries
  `Cache-Control: no-store`, so the browser cannot restore an internal page from
  its cache or back-forward cache after sign-out, expiry or revocation. The
  sign-in page is served with `Cache-Control: no-store` too, so it never
  captures a stale `return_to`.
- API, SSE and WebSocket: gated by the same layer on the same credential, so
  there is no second place where the rule can drift.
- The gate fails closed: an error while evaluating the credential, an
  unreadable session table, or an unparseable header is a denial.

**No internal bundle for the unauthenticated.** The sign-in page must not be
the application shell with a sign-in panel on top. The CSR build gains a
second, minimal entry for `/auth/sign-in` (own HTML, own script, own CSS) that
imports nothing from the portal, admin or dashboard route trees. The full
bundle and every route chunk are served only to an authenticated request. The
build emits the allow-list manifest, and a build check fails when a file on the
manifest imports a module outside the sign-in entry's closure. This is what
makes "the response body contains no portal markup or data" true by
construction, not by hope.

**No in-page placeholder.** The notice at `account-limits.tsx:370-381`, the
`SIGN_IN_COMMAND` hint and `isSignInRequiredError` handling in that page are
removed. A `401 data-auth-required` received by a mounted page means the session
ended mid-use, and the response is the same everywhere: clear the DOM and
navigate to sign-in (`auth-redirect.ts` is enabled whenever the gate is on,
including local mode, replacing the `disabled` policy of C5). The Electron
window follows the same rule.

### App-brokered credentials

**Idea.** The daemon and the Agent Harbor app share a device-local secret that
lives in the OS secure store, where the OS (on macOS) lets only Agent Harbor
binaries read it. The app proves possession of that secret to the daemon and
receives a short-lived session credential for its window. A browser, another
user, a page in a browser and a browser extension never hold the secret, so
none of them can obtain a session. Another process of the same user is stopped
only where the OS binds the secret to the app (macOS); see the threat model for
Linux and Windows. This narrows the gap in C9 (it does not close it on Linux or
Windows): the
control socket attests the peer's sandbox and, on macOS only, its signature; the
secure-store secret is the second factor that does not depend on the peer being
attested. Serves: PLCS-AREQ2.

**The device secret `K_webui`.** 32 random bytes, generated by the first Agent
Harbor process that finds none, stored in the OS secure store through the
existing `keyring_core` abstraction (C14) under service `agent-harbor` and
account `webui-access/<install-id>`. It is used for nothing else, and it is not
derived from, and cannot unwrap, any vault key
([Key hierarchy](#key-hierarchy)): a separate random value, so a leak of one
cannot reach the other. It is held in `zeroed-on-drop` buffers and never formatted
into an error or log.

**Minting a session (the exchange).**

1. The app asks `GET /api/v1/auth/app-challenge` and receives a server nonce
   `n_s` (128 bits, single use, valid 30 s, bound to the connection's Host).
2. The app computes `proof = HMAC-SHA-256(K_webui, "ah-webui-app-session/v1" || n_s || n_c || client_id)` with its own nonce `n_c` and sends
   `POST /api/v1/auth/app-session {client_id, n_c, proof}`.
3. The daemon checks the proof in constant time against its copy of `K_webui`
   (read from the same store at start), consumes `n_s` whether or not the proof
   is right, and on success returns a new 256-bit session secret. Like today's
   secrets (C8) it is kept only as a SHA-256 digest, has a TTL (12 h absolute,
   30 min idle, proposed), and is bound to the `client_id`.
4. `K_webui` never crosses the wire, and a recorded exchange cannot be replayed
   because `n_s` is single use.

**Presenting the session.** In `app-brokered` mode the credential is presented
as `Authorization: AhUiToken <session>` and nothing else is accepted for the
WebUI. The app's window attaches it in the main process to **every** request to
the daemon origin, including page loads and assets (C11 limits it to data
paths today), so the renderer's script never sees it and a page script cannot
leak it. No cookie is set in this mode, so cross-site request forgery has no
ambient credential to ride on. The WebUI is shown only inside the app window;
the `agent-harbor://` link on the sign-in page asks the OS to open or focus the
app and carries no secret.

**Entry points.**

- The app opens its window on the daemon and brokers the session itself.
- `ah webui --open` in the default mode asks the app to open or focus its
  window. If no app is installed or reachable it exits non-zero with a message
  that names the `link` escape hatch. It never opens a bare browser tab. (This
  replaces today's silent signed-out fallback, C10.)
- `ah webui` without `--open` prints the daemon URL and a line saying that the
  address is reachable only through the app.
- A bare browser at the daemon address is redirected to `/auth/sign-in`, which
  offers to open the app and, only in `link` mode, explains the link flow.

**Threat model.** Attackers and what stops each. "Residual" states what the
design does not claim.

| Threat                                                                   | Defense                                                                                                                                                                                                                                                               | Residual                                                                                                                                                                                                                                                                                                                                                                                     |
| ------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Another local user                                                       | Loopback-only bind by default; per-user control socket and secure store; no credential in a shared place (the link redirect file is owner-only, `webui.rs:288-330`).                                                                                                  | A multi-user host that deliberately binds a non-loopback address is outside this spec and refuses `app-brokered` unless TLS and a client credential are configured.                                                                                                                                                                                                                          |
| Another process of the same user                                         | No cookie, no query secret, no unauthenticated mint. Obtaining a session needs `K_webui`: on macOS the Keychain trusted-application list gives a visible prompt to any other binary; on Windows and Linux see the tier note below.                                    | Windows Credential Manager and the Linux Secret Service do not bind to the app (C15). There the secret raises the bar over today (C9 mints freely) but a same-user process that reads the store can mint. Linux gets real binding from the key-custody broker, tracked in Sensitive-Store-Key-Custody. The confused-deputy case (driving the real app) is not stopped here, as in SDS-AREQ1. |
| Browser extension                                                        | The window that holds the session is the app's own, not the user's browser profile; the session is never in a cookie jar, `localStorage`, or a URL a browser records.                                                                                                 | An extension cannot reach the app window. An extension that makes requests from the user's browser to the daemon has no credential and is redirected.                                                                                                                                                                                                                                        |
| Other website in the user's browser (CSRF)                               | No ambient credential in `app-brokered` mode. In `link` mode: `SameSite=Strict` cookie, `Sec-Fetch-Site` same-origin required on every state change, the custom `X-AH-Requested-With` header on refresh posts (C12, `data_auth.rs:171-230`).                          | A browser without Fetch Metadata falls back to `SameSite` alone, as today; `link` mode is the opt-in for developers.                                                                                                                                                                                                                                                                         |
| DNS rebinding to `127.0.0.1`                                             | Every request, public ones included, must carry a `Host` in the allow-list built from the bound address (`127.0.0.1:<port>`, `localhost:<port>`, `[::1]:<port>`); anything else gets `403 host_not_allowed` before routing. The rebound page has the attacker's Host. | None for a browser that sends `Host` truthfully; no cookie or header is sent to a rebound origin anyway.                                                                                                                                                                                                                                                                                     |
| Cross-origin reads (CORS)                                                | `app-brokered` mode configures no cross-origin allowance: the `localhost:3000` allow-list and `enable_cors = any` (C12) are dropped, and `enable_cors` is refused at config load in this mode. A dev server opts in per origin, in `link` mode only.                  | None.                                                                                                                                                                                                                                                                                                                                                                                        |
| Secret in a URL (history, `referrer`, logs, shell history, process list) | `app-brokered` puts no secret in any URL. `link` mode keeps its existing controls: single use, 120 s TTL, owner-only redirect file with `no-referrer`, query not logged (C10, C13); the exchange answers with `303` to `/` so the code is not the final URL.          | In `link` mode the code is in the redirect file and the one history entry for the exchange URL until it is used or expires.                                                                                                                                                                                                                                                                  |
| Stale or stolen session                                                  | Short TTLs, idle timeout, revocation (below), `no-store`, no cookie in `app-brokered`.                                                                                                                                                                                | A session read from the app window's memory while it is live (endpoint compromise, out of scope as in the threat model above).                                                                                                                                                                                                                                                               |
| Raw secret in logs                                                       | See "Privacy and audit" below.                                                                                                                                                                                                                                        | None.                                                                                                                                                                                                                                                                                                                                                                                        |

**Modes.** Set by `webui.access` in the user configuration (the standard
[Configuration](Configuration.md) hierarchy) and, for a single run, by flag.

| Mode                     | Meaning                                                                                                                                                                                                                                                                                                                                                                                       |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `app-brokered` (default) | Everything above. The only credential for the WebUI is a session brokered by the app from `K_webui`.                                                                                                                                                                                                                                                                                          |
| `link`                   | Today's one-time-link flow (C8, C10) for developers and as an escape hatch. Requires an explicit `--link` flag or `webui.access = "link"`. Every run prints a warning on stderr (not stdout, so a printed URL stays machine-readable); every page carries a persistent banner (`data-testid="link-mode-banner"`); the daemon emits an audit event at start. Cookie rules of C8 and C12 apply. |
| `off`                    | **Rejected.** A configuration that asks for an unauthenticated WebUI fails to load with an error that names PLCS-AREQ1. There is no mode in which internal pages render without a credential.                                                                                                                                                                                                 |

An unknown value of `webui.access` also fails to load; it is never read as
`link`.

**Secure-store failure is fail-closed.** If the daemon cannot read or create
`K_webui` (store locked, absent, denied, or not linked into the build), then:

- the daemon serves only the public surface, and `GET /api/v1/auth/status`
  reports `store: "unavailable"` with a stable code (`locked`, `absent`,
  `denied`, `not-built-in`, `acl-mismatch`);
- the sign-in page shows the code, what to do for the current OS, and the
  explicit escape hatch (`ah webui --link` or `webui.access = "link"`);
- `ah webui --open` exits non-zero with the same message and opens nothing;
- `ah health` reports the failing check next to the existing keychain ACL
  checks;
- nothing falls back on its own: no file-held secret, no link mode, no
  unauthenticated serving. A persisted file fallback exists only as the explicit
  opt-in of open decision D4.

**Cross-platform secure-store mapping.**

| Platform | Store                                   | Backend (exists, C14)                                                             | App binding                                                                                                                                      | Headless / failure behavior                                                                                                                                                                                            |
| -------- | --------------------------------------- | --------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| macOS    | Keychain generic password               | `apple_native_keyring_store`; trusted-application ACL through `ah-macos-keychain` | Yes: only the listed Agent Harbor binaries read it without a prompt                                                                              | A locked keychain or a refused prompt maps to `locked`/`denied`; the user is told to unlock or approve. An ad-hoc-signed build is asked again after each update (see custody spec); that is a prompt, not a downgrade. |
| Linux    | Secret Service (GNOME Keyring, KWallet) | `dbus_secret_service_keyring_store` (build feature `vault-os-keychain`)           | No (any same-user client on the session bus). Real binding is the key-custody broker (separate uid, `SCM_PIDFD`), an upgrade, not a prerequisite | No session bus (SSH, container, CI) or no feature: `absent`/`not-built-in`; fail closed, explicit `link` is the way through. The kernel keyring is not used, because it does not survive reboot.                       |
| Windows  | Credential Manager (generic credential) | `windows_native_keyring_store`                                                    | No (same-user processes can read it); VBS enclave or a broker service are the upgrade options in the custody spec                                | Store error maps to `denied`; fail closed as above.                                                                                                                                                                    |

**Rotation and revocation.**

- `K_webui` rotates on demand (`ah webui rotate-access`), on a schedule
  (proposed 90 days), when `ah health` finds the store item's access list
  changed or another build created it, and on reinstall of the app. Rotation
  writes the new secret to the store first, switches the daemon's verifier, then
  revokes every session minted under the old secret.
- Sessions end at their TTL, at idle timeout, at daemon restart (secrets live in
  memory only, C8), and on `ah webui revoke`, which drops every session and
  closes open SSE streams and WebSockets within 5 s.
- The window that is revoked mid-use gets `401` on its next request and
  returns to sign-in (no placeholder).
- A connection-bound token (C11, `UI_CREDENTIAL_CONNECTION_GUI_TOKEN`) is
  revoked when its control connection closes. App sessions keep that rule where
  the app holds such a connection.

**Privacy and audit.** No raw `K_webui`, session secret, challenge, proof,
login code or cookie value is logged, traced, put in an error message, a panic
payload, a crash report, an audit field or a URL. Identifiers in logs are the
short digest prefix the code already uses (`UiCredentialId::short`,
`data_auth.rs:358`). The request span keeps recording method and path only
(C13); a `return_to` in a log line is the path with its query stripped.
Audit events (target `ah_audit`, in the style of C13), each with a reason code
and no secret:

| Event                            | When                                                                                                                                                                                                                                                              |
| -------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `webui_app_session_minted`       | A proof was accepted. Fields: `client_id`, session short id, expiry.                                                                                                                                                                                              |
| `webui_app_session_refused`      | Reason: `bad_proof`, `expired_challenge`, `replayed_challenge`, `rate_limited`.                                                                                                                                                                                   |
| `webui_gate_denied`              | A request was refused at the door. Fields: class (`navigation`, `asset`, `api`, `stream`), path without query, reason (`no_credential`, `expired`, `revoked`, `host_not_allowed`, `origin_not_allowed`). Rate limited per class so a scan does not flood the log. |
| `webui_session_revoked`          | Revoke, rotate, idle timeout. Count only.                                                                                                                                                                                                                         |
| `webui_secret_rotated`           | `K_webui` rotated; reason.                                                                                                                                                                                                                                        |
| `webui_secret_store_unavailable` | The failure code of the store, on start and on each retry.                                                                                                                                                                                                        |
| `webui_access_mode_link`         | The daemon started or served a link exchange in `link` mode.                                                                                                                                                                                                      |
| `ui_login`, `ui_login_failure`   | Existing (C13); only in `link` mode.                                                                                                                                                                                                                              |

**Composition with existing sign-in, enrollment and interactive login.**

- **Platform sign-in (`ah login`, hosted auth).** Orthogonal. This design
  answers "is this window the user's Agent Harbor app on this device";
  platform identity answers "who is the user to the platform". In local and
  self-hosted use only the first applies. When the hosted platform is enabled
  (`platform.enabled`), the existing hosted door (C2) keeps governing the
  hosted origin unchanged; a local daemon in platform mode requires the device
  credential first, then the platform session for platform features. Neither
  replaces the other.
- **Device enrollment and the vault.** `K_webui` is not a vault key and not a
  device key ([Device Enrollment and Trust](#device-enrollment-and-trust)).
  Enrolling or removing a device neither creates nor reads it, and unlocking the
  vault does not unlock WebUI access.
- **Interactive login requests.** [Interactive-Login-Requests.md](Interactive-Login-Requests.md)
  surfaces a request as an Inbox card with an embedded browser surface. The
  card and the surface's proxy routes are WebUI routes behind the same gate.
  With no app window open, a pending request waits in the Inbox until the user
  opens the app; nothing opens a gated page in a bare browser. The provider
  login completed inside the surface is unrelated to the WebUI credential.
- **Session listener.** The token-only loopback port for sandboxed sessions
  (`data_auth.rs:29-32`, `session_listener_gate`) is unchanged and serves no
  WebUI.
- **Other REST callers.** The CLI and local tools already reach the daemon
  without a UI credential on non-data routes (C7). Stage 2 of the milestone
  gates all of `/api/v1` and gives the CLI a credential through the existing
  control-socket mint (`cli_ui_credential`, `webui.rs:134`). That is wider than
  the browser surface and needs an inventory of in-repo clients first (open
  decision D6).

### Test strategy (hermetic)

Hermetic means no live account, no real browser profile and no real keychain.
Each mock below is justified in the header comment of its test file, as the
shared mocking rule ("mocks must be justified") requires.

1. **Guard unit tests** (Rust, `ah-rest-server`, plus Vitest for the browser
   guard). The gate is a pure decision function (request class, credential
   state, mode) over a table: every row of the gate matrix is a case; plus
   property tests that a `return_to` is always a same-origin path or `/`, that
   a path with a `code`/`token` query loses it, and that any evaluation error is
   a denial. Vitest covers the client rule: a mounted page that gets
   `data-auth-required` clears its DOM and navigates, and renders no notice.
2. **Real-router contract tests** (Rust, `tower::ServiceExt::oneshot` on the
   real assembled router with the real `UiAuth`, no mock of the daemon). For
   every non-public route family: no credential gives `401` JSON (API, stream,
   upgrade) or `303` (navigation) and a body with no portal markup; a
   credential minted over the real exchange gives `200`; an expired, revoked
   or tampered session gives `401`; a WebSocket upgrade and an SSE request are
   refused before any frame. A public-surface test enumerates the router's
   routes and fails when a route is neither on the public list nor gated, so a
   new route cannot be added ungated by accident.
3. **Playwright e2e against the real daemon and the built bundle**
   (`webui/e2e-tests`). For each portal route (`/portal`, `/portal/account-limits`,
   `/portal/credentials`, `/portal/usage`, `/portal/settings`, `/portal/team`,
   `/portal/billing`, `/portal/executors`, …, and `/`, `/admin`, `/tasks/x`) an
   unauthenticated visit: the first response is `303` to
   `/auth/sign-in?return_to=…`; every response of the exchange is recorded with
   `page.on('response')` and the test asserts on those bodies, not only on the
   screen: no body contains the portal layout (`portal-main`, nav labels), a
   page title, or any `account-limits` string; no response is a route chunk
   outside the sign-in manifest; no `/api/v1` response is `200` except the
   public ones; the DOM has no `main#portal-main`. Also: a deep link keeps its
   `return_to` through sign-in and lands on the page after a brokered session;
   after revocation the next click lands on sign-in with an empty DOM; after
   sign-out the back button shows sign-in, not the internal page (`no-store`).
4. **Regression test for the account-limits leak.** Written first and run on
   the unfixed tree to see it fail: start the daemon in default mode, open
   `/portal/account-limits` with no credential, and assert that the
   `account-limits-sign-in-required` test id is absent, the URL is the sign-in
   page, and no `portal.tsx` layout markup was served. On the unfixed tree it
   fails because the shell and the notice render (C1-C6). The existing
   `hosted-auth-boundary.test.tsx` cases that assert a local-mode portal renders
   its children for everyone encode the old behavior and are rewritten, not
   deleted.
5. **API 401 contract tests.** Every route family returns the same problem
   document for "no credential" (`401`, type `data-auth-required`,
   `WWW-Authenticate` naming `AhUiToken`), no data field, no route-specific
   detail, identical body for an existing and a non-existing path; the same for `404`,
   `405` and `500` bodies, which never echo a path or route name.
6. **Keychain abstraction with a fake store.** The brokered exchange is tested
   against the `keyring_core` mock store (`install_mock_keystore`,
   `unlock.rs:381-387`). Justification: CI has no macOS Keychain, Secret
   Service or Credential Manager, and a test must not touch the developer's real
   store. The fake is exercised through the same trait as the real stores, so
   what it proves is the daemon's and app's logic (challenge, proof, replay,
   rotation, revoke), not the OS binding. The OS binding is NEEDS-LIVE. Fault
   injection (locked, absent, denied) comes from the mock's error injection.
   A second suite uses the throwaway keychain of `ah-macos-keychain`
   (`Keychain::create_unlocked`) on macOS runners, which is a real store.
7. **CSRF, rebinding and Host-header tests.** Requests with `Host:
evil.example`, `Host: 127.0.0.1.evil.example`, a missing `Host`, and an IPv6
   literal: `403 host_not_allowed` on every route including public ones. A
   foreign `Origin` or `Sec-Fetch-Site: cross-site` on a state change: refused.
   A CORS preflight from a foreign origin: no `Access-Control-Allow-Origin`.
   `enable_cors = true` in `app-brokered` mode: config load fails. A `?code=`
   or `?token=` on any route other than the link exchange is ignored and never
   authenticates. In `link` mode the cookie is refused without
   `Sec-Fetch-Site: same-origin` on a state change.
8. **Link-mode warning.** `ah webui --link --login-url` writes the warning to
   stderr and only the URL to stdout; the page carries `link-mode-banner`; the
   audit event is emitted; a config of `link` without the flag still warns.
   `webui.access = "off"` and an unknown value fail to load.
9. **Fail-closed on secure-store failure.** With the fake store set to each
   failure code, the daemon starts, serves only the public surface, reports the
   code on `/api/v1/auth/status`, mints nothing, `ah webui --open` exits
   non-zero and spawns no browser (the opener is injected and asserted
   uncalled), and no file appears in the state directory (no silent fallback).
10. **Secret hygiene.** With a fixed RNG the secrets are known to the test; the
    suite captures tracing output, audit events, error strings and the
    redirect file, and asserts that none contains `K_webui`, a session secret,
    a nonce, a proof or a code. Fixtures are invented values, never real ones.

### Open design choices for the operator

All are proposed, pending the operator. The recommended default is what the
milestone implements unless the operator decides otherwise.

| #   | Choice                                                      | Options                                                                                                                             | Recommended default (proposed, pending operator)                                                                                    |
| --- | ----------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| D1  | What the app presents                                       | (a) a session minted from `K_webui` by challenge-response; (b) the existing control-socket GUI token only                           | (a), keeping (b) as the transport the app already uses; it adds the second factor that C9 lacks on Linux and Windows                |
| D2  | Where the credential travels                                | (a) `Authorization` header injected by the app main process; (b) a `Secure` cookie set in the app's session                         | (a): no ambient credential, no CSRF surface, not readable by page script; (b) only if a webview cannot inject headers on page loads |
| D3  | Should a plain browser ever be admitted in the default mode | (a) never; (b) after the user approves a pairing prompt in the app                                                                  | (a). (b) is a later extension and needs its own threat model                                                                        |
| D4  | Linux or Windows without a usable store                     | (a) fail closed, `link` is the explicit way; (b) also allow an opt-in 0600 file secret                                              | (a). (b) would weaken PLCS-AREQ2 for headless hosts; only on a separate decision                                                    |
| D5  | Session lifetime                                            | 12 h absolute as today, with or without an idle timeout                                                                             | 12 h absolute and 30 min idle, refreshed by the app silently while the window is open                                               |
| D6  | Breadth of stage 2                                          | (a) gate pages, assets, data endpoints, streams, upgrades only; (b) also every other `/api/v1` route (CLI gets a minted credential) | (a) first, (b) after an inventory of in-repo callers; both are in the milestone, (b) separately mergeable                           |
| D7  | Sign-in page bundle                                         | (a) separate minimal entry; (b) the same shell, hidden until sign-in                                                                | (a): the only option that satisfies PLCS-AREQ1 by construction                                                                      |
| D8  | `K_webui` rotation interval                                 | 30 / 90 days / on demand only                                                                                                       | 90 days and on demand, and on any ACL-change finding                                                                                |
| D9  | Whether `link` mode keeps the cookie                        | (a) keep today's cookie; (b) switch to the header too                                                                               | (a), unchanged, so the dev and escape-hatch flow does not change behavior                                                           |
| D10 | `GET /api/v1/auth/status` content                           | minimal (`access`, `store`) vs also version                                                                                         | minimal; the version stays behind the gate                                                                                          |

## Security Considerations

### Enterprise credential-storage policy (override)

An enterprise tenant policy — the offline-vault policy of
[`Enterprise-Control-Plane.md`](../platform/specs/Enterprise-Control-Plane.md)
§2.2 — **overrides** the individual-user storage defaults (plaintext registry
entries and long-lived persistent native credential files are the personal-use
posture, never the enterprise posture). Under enterprise credential storage:

- No plaintext registry entries and no persistent native credential files holding
  long-lived secrets; only vault-wrapped blobs and short-lived, lease-bound material
  touch disk.
- Every projected credential is served through a **vault-backed helper/proxy that
  requires a fresh server-signed `credential_use_permit`** (max 15-minute TTL) before
  each unwrap/use, rather than a bare file copy that outlives the session.
- Unavoidable local material is **OS/TPM-bound** (sealed, non-exportable), with
  **mandatory wipe-on-next-contact** after lease expiry or deprovision.
- Because a cached plaintext secret cannot be cryptographically un-read, **true
  revocation is upstream rotation**: the deprovision cascade eagerly drives the
  `rotation_required` path (see [Membership and rotation](#membership-and-rotation))
  for every cached or team-shared credential. The [ECP erasure
  inventory](../platform/specs/Enterprise-Control-Plane.md) §5.2 enumerates the
  per-store erasure obligations these caches carry.

The individual-user defaults in
[Credentials-Management.md](Credentials-Management.md#enterprise-credential-storage-policy-override)
remain unchanged for personal workstations.

- The platform is untrusted for confidentiality; correctness of the zero-knowledge
  property rests on: per-secret DEKs, the commitment tag, Ed25519 provenance
  signatures, and out-of-band device-key fingerprint verification.
- The platform is untrusted for the labels of an object too: the vault, id and
  version it serves an object under are checked against the
  [object binding](#object-binding), never taken unchecked, and the tombstone
  flag is sealed inside the object, where the platform cannot see it.
- Member removal does **not** by itself revoke knowledge of already-read secrets;
  the UI must make upstream rotation the explicit completing step.
- Passkey-PRF and recovery shards must always be co-enrolled with a non-hardware
  fallback to avoid unrecoverable lockout.
- 2FA automation lowers the MFA guarantee; the stricter-tier collection,
  hardware-bound unlock, scoped-token preference, and audit are mandatory
  mitigations, surfaced to the user.
- All crypto parameters (Argon2id cost, key version, AEAD id) are stored with the
  ciphertext so they can be upgraded without a flag day.

## Testing Strategy

Three tiers, each owned by the repo that owns the code under test (sequenced in
detail in [Platform-Login-and-Credential-Sync.milestones.org](../milestones/Platform-Login-and-Credential-Sync.milestones.org)):

1. **Crypto unit + property tests** (`ah-vault-crypto`, pure, no I/O). Round-trip
   tests (seal↔open, wrap↔unwrap, sign↔verify, derive↔re-derive) plus
   property-based tests (`proptest`) over random inputs asserting the invariants:
   open inverts seal only for the correct key, any wrong key or tampered byte
   always fails, the commitment tag binds the ciphertext to its key, a vault
   object opens only under the vault id, object id, version and tombstone flag
   it was sealed with, and Shamir _k_-of-_n_ reconstructs while _k−1_ reveals
   nothing. Plus known-answer vectors for TOTP (RFC 6238), Argon2id and the
   object binding encodings.
2. **Vault-model + CLI tests** (`ah-vault`, `ah-cli`). Registry round-trips,
   in-process multi-device key handling, unlock backends, and CLI flows via the
   existing `assert_cmd` + `tempfile` + `XDG_*`-override harness against a _mock_
   platform.
3. **Platform endpoint integration tests** (platform repo,
   `ah-vault-sync/tests`). These follow the established `ah-platform-api/tests`
   harness — build the axum `Router` with `PlatformApiState` over an in-memory
   SQLite `AnyPool`, mint a bearer JWT via `ah_auth::create_access_token`, and
   drive `tower::ServiceExt::oneshot` requests asserting status and decoded
   bodies — exercising `/api/v1/vault/` at the HTTP layer. They directly assert
   the **zero-knowledge invariant** (stored objects are opaque ciphertext) and
   tenant isolation. A small number of cross-repo end-to-end tests cover the
   `ah login` → enroll → two-device-sync path.

4. **WebUI door gate and app-brokered access tests** (`ah-rest-server`, `webui`,
   `ah-cli`). Proposed; the hermetic plan, including the fake secure store and
   the account-limits regression test, is in
   [Test strategy (hermetic)](#test-strategy-hermetic).

## Crate Plan

| Crate                  | Location                                                  | Responsibility                                                                                                                                             |
| ---------------------- | --------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah-vault-crypto`      | `crates/ah-vault-crypto/`                                 | Pure crypto: envelope encryption, AEAD + commitment, X25519/Ed25519 wrap/sign, Argon2id 2SKD, HKDF, Shamir. No I/O.                                        |
| `ah-vault`             | `crates/ah-vault/`                                        | Vault model over `ah-credentials`: objects, DEK/Team-Key/UMK lifecycle, epochs, device/membership state, unlock backends (`keyring`/`tss-esapi`/WebAuthn). |
| `ah-vault-sync-client` | `crates/ah-vault-sync-client/`                            | Sync protocol client over `ah-rest-client` (push/pull, conflict resolution, SSE invalidation).                                                             |
| `ah-vault-sync`        | `platform/crates/ah-vault-sync/`                          | Platform-side blind relay + metadata authority + audit, mounted under `/api/v1/vault/`.                                                                    |
| `ah-authenticator`     | `crates/ah-authenticator/`                                | `AuthenticatorService` trait + Human/TOTP/WebAuthn implementations for the automation API.                                                                 |
| `ah-cli`               | `crates/ah-cli/src/login.rs`, `logout.rs`, `credentials/` | `Login`/`Logout` clap subcommands + new `ah credentials` subcommands, dispatched from the `Commands` enum.                                                 |

Each crate is library-first and independently testable (matching repo
conventions); the CLI is a thin orchestration layer with no crypto logic inline.

## References

Authoritative sources for the primitives and trade-offs above:

- Envelope encryption / key versioning — HashiCorp Vault Transit:
  <https://developer.hashicorp.com/vault/docs/secrets/transit>; Google Cloud KMS
  envelope encryption: <https://docs.cloud.google.com/kms/docs/envelope-encryption>
- AEAD choice & key commitment — XChaCha20-Poly1305 (libsodium):
  <https://libsodium.gitbook.io/doc/secret-key_cryptography/aead>; "How to Abuse
  and Fix Authenticated Encryption Without Key Commitment" (eprint 2020/1456):
  <https://eprint.iacr.org/2020/1456.pdf>; Partitioning Oracle Attacks (eprint
  2020/1491): <https://eprint.iacr.org/2020/1491.pdf>
- Recipient wrapping & sender-authentication gap — age (Filippo Valsorda):
  <https://words.filippo.io/age-authentication/>
- Reference vault designs — 1Password Security Design (2SKD / AUK):
  <https://1passwordstatic.com/files/security/1password-white-paper.pdf>;
  Bitwarden Security Whitepaper (org key, trusted devices, member removal):
  <https://bitwarden.com/help/bitwarden-security-white-paper/>
- Password KDF — Argon2id (PHC / OWASP guidance):
  <https://datatracker.ietf.org/doc/html/rfc9106>
- Hardware unlock — WebAuthn PRF extension:
  <https://www.w3.org/TR/webauthn-3/#prf-extension>; FIDO2 `hmac-secret`; Linux
  trusted/encrypted keys (TPM):
  <https://docs.kernel.org/security/keys/trusted-encrypted.html>
- TOTP — RFC 6238: <https://www.rfc-editor.org/rfc/rfc6238>; Device flow — RFC
  8628: <https://www.rfc-editor.org/rfc/rfc8628>; PKCE — RFC 7636:
  <https://www.rfc-editor.org/rfc/rfc7636>
- Group keying (deferred) — MLS / RFC 9420:
  <https://www.rfc-editor.org/info/rfc9420/>; Shamir Secret Sharing:
  <https://en.wikipedia.org/wiki/Shamir%27s_secret_sharing>
