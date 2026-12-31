<!-- cspell:ignore Argon Poly XChaCha dalek openmls Shamir hmac salamanders rewrap kek deks libsodium DPAPI keyring esapi orchestrator reauth claudeai webauthn totp passkey passkeys Bitwarden keypairs footgun HKDF libsecret CTAP Filippo Valsorda unlockable -->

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
  `ah login` _consumes_ it.
- Replacing the executor **PKI mechanism** — the mTLS identity model
  (`ah-identity-provider`, SPIFFE/Vault/Files/Exec) is specified in
  [Executor-Enrollment.md](Executor-Enrollment.md) and this document does not
  change it.

  **It is NOT a non-goal to replace the enrollment _step_.** `ah login` is the
  only action a user performs on their own machine: it authenticates, syncs
  credentials, and makes the host available as an executor, with no `ah enroll`,
  no bootstrap token and no administrator. See the "this machine joins the
  user's fleet" side effect under [`ah login`](#ah-login) below, normative in
  [Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine).

  _An earlier wording of this bullet said executor enrollment was "a separate
  concern from user credentials", which reads as "enrollment is out of scope"
  and contradicts this document's own body sixty lines later. Corrected
  2026-12-31 after it misled a reader into reporting that the specification
  required a separate enrollment step._

- Managing the lifecycle of the upstream secrets themselves (e.g., it does not
  decide when a GitHub token must be rotated); it stores, syncs, shares, and can
  _drive_ refresh, but the provider remains the source of truth for validity.

## Relationship to Existing Systems

Agent Harbor has three pre-existing, deliberately separate credential surfaces.
This initiative adds a fourth and wires it to the first.

| Surface                                                                     | Scope                                                                                                                                  | Owner                                            | This doc                                           |
| --------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------ | -------------------------------------------------- |
| `ah credentials …` ([Credentials-Management.md](Credentials-Management.md)) | Third-party **agent** tokens (Codex, Claude, Cursor, Gemini…), stored locally, optionally AES‑256‑GCM + Argon2id encrypted per account | `ah-credentials`, `ah-cli`                       | **Extended** into a synced E2E vault               |
| Platform user auth ([Platform-Commercial.md](Platform-Commercial.md))       | Human identity for `agent-harbor.com` (email/passkey/OAuth/SSO → JWT)                                                                  | `ah-auth` (platform submodule)                   | **Consumed** by `ah login`                         |
| Executor enrollment ([Executor-Enrollment.md](Executor-Enrollment.md))      | Machine ↔ control-plane mTLS identity (SPIFFE/Vault/Files/Exec)                                                                        | `ah-identity-provider`, `ah-enroll-config`       | **PKI unchanged; the _trigger_ is now `ah login`** |
| **Credential vault** (this doc)                                             | E2E-encrypted sync + team sharing of the agent tokens above                                                                            | new `ah-vault` crates + platform `ah-vault-sync` | **New**                                            |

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
   the daemon runs — no `ah enroll`, no bootstrap token, no administrator. The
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
   `--no-sync` does not disable it — it only skips the vault. Two configuration
   knobs govern the behaviour, and they are orthogonal
   ([CLI/server.md](CLI/server.md#ah-server-autostart--ah-server-remote-tasks)):

   | Knob                                                                    | Decides                                                                                                                                  | Default  |
   | ----------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- | -------- |
   | `ah server remote-tasks enable\|disable` (`daemon.accept-remote-tasks`) | whether this host acts as an executor for the logged-in server                                                                           | enabled  |
   | `ah server autostart enable\|disable\|status`                           | whether Agent Harbor starts at system start-up, so the host is an executor across reboots rather than only while a daemon happens to run | disabled |

   Fleet enrollment lasts only as long as the daemon runs, so a host that should
   be a durable executor needs `autostart` as well as `remote-tasks`.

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
  recommended baseline and the foundation for account recovery.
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

  > [!IMPORTANT]
  > **Implementation status: M5 _as shipped_ did not satisfy this rule.**
  >
  > [M5 "Unlock Backends"](../milestones/Platform-Login-and-Credential-Sync.milestones.org)
  > was marked `completed` while `crates/ah-vault/src/unlock.rs` derived the root
  > unlock key as `HKDF(PRF_output, "AH/vault/passkey-prf/v1")` — **one factor**,
  > under **no declared RP ID**, with **no** `authenticatorData` parsing anywhere
  > in the crate. All three of the requirements above were absent, not merely
  > weakened: there was no `local_device_secret`, the string
  > `vault.agent-harbor.com` did not appear in the crate, and nothing read a
  > signed extension output.
  >
  > That is a broken invariant rather than a missing hardening step. With a
  > single factor, a PRF output harvested by AH-served JavaScript **is** the root
  > unlock key, which is precisely what the paragraph above says must never be
  > true. The spec was right; the code did not implement it; and the milestone
  > ledger said it did.
  >
  > **Fixed by [TPWI M9](../platform/specs/Third-Party-Web-Integration.part1-M0-M10.milestones.org)**
  > (`crates/ah-vault/src/unlock/{rp_id,client_root,device_secret,prf,operator_private}.rs`
  > and `platform/…/third_party/transport_b/prf_extension.rs`). The
  > `local_device_secret` half of the combiner is _provided by_ **TPWI M23**
  > (`local_native_operator_private`); M9 defines the seam
  > (`LocalDeviceSecretSource` + `ClientRoot`) and refuses every replaceable
  > root, and M23 makes the root's claim about itself true by external
  > measurement.
  >
  > **If you enrolled a passkey before this fix**, your vault is still
  > unlockable and is reported as **not operator-private** by
  > `ah credentials unlock-method show`, which prints
  > `Operator-private: NO` followed by one line per defect (and, with `--json`,
  > the `operator_private` / `operator_privacy_defects` members).
  >
  > Repairing it means re-enrolling the passkey path from a non-replaceable
  > client root. **There is no CLI command for that yet**:
  > `ah credentials unlock-method rotate passkey` currently refuses with
  > _"rotate is only wired for os-keychain in this CLI build"_, because a
  > passkey re-enrollment needs both an interactive WebAuthn driver and a real
  > `local_device_secret`, and the only thing a flow without the latter could
  > enroll is the single-factor path this fix exists to remove. Both arrive with
  > **TPWI M23**; until then the repair is the library API
  > (`Vault::migrate_passkey_to_two_factor`), which is complete and tested.
  >
  > Until the vault is repaired, the `local_native_operator_private` / "AH
  > cannot exfiltrate" consent copy **must not** be shown for it.

### Device Enrollment and Trust

A device joins by generating its own X25519/Ed25519 keypair locally and getting
the UMK wrapped to its public key:

- **First device** (vault creation): generates the UMK and identity keypairs,
  wraps the UMK under the chosen unlock path(s), uploads only ciphertext + public
  keys.
- **Additional device**: generates its keypair, uploads its public key, and
  requests enrollment. An **already-trusted device** (or the user
  re-authenticating with passphrase/passkey) wraps the UMK to the new device's
  public key. To defend against a malicious server substituting a public key, the
  approving device displays a **fingerprint / verification phrase** for
  out-of-band comparison, and the inviter **signs** the new device key with their
  Ed25519 key.
- **Device revocation** (`ah credentials device revoke` or `ah logout
--forget-device`): the platform drops that device's wrapped UMK and public
  keys. Because a revoked device may have cached the UMK, revocation **triggers a
  UMK rotation** (re-wrap to remaining devices) when the threat warrants it.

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

- **Add member.** An existing member's client fetches the new member's public key
  and wraps the Team Key to it. No ciphertext is re-encrypted.
- **Remove member.** The hard case. Stopping future wraps is trivial, but the
  removed member already saw any plaintext they had access to and may have cached
  ciphertext + their key. Removal therefore **rotates the Team Key** and re-wraps
  affected DEKs under the new Team Key:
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
  archived. A client that cannot read a secret can still _rewrap_ it to a new key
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
- **Server enforcement is advisory** (defense in depth + audit): the platform may
  reject writes from non-authorized identities, but the authoritative guarantees are the
  refresher signature and the admin-signed membership chain, neither of which it can
  forge.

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
  the server may **order and store** these but they are advisory. **Security-authoritative
  bindings are NOT server-authoritative:** user ↔ device ↔ team membership, role
  assignments (incl. `authorized refresher`), and members' public keys live in a
  **team-admin-signed `team-membership` object** (signature chain rooted in the team
  creator's device-held admin key). Clients authenticate every public key and role from
  that signed chain, never from a server assertion — so a compromised server cannot
  inject an attacker key/role. The server stores the chain blindly and enforces only
  optimistic-concurrency ordering.
- **Ordering & conflict resolution.** Each object has a monotonically increasing
  version; the server orders writes and rejects stale-version writes
  (optimistic concurrency). Credentials are last-writer-wins keyed on the
  [AH-Managed Agent Homes freshness rules](Credentials-Management.md#ah-managed-agent-homes-and-subscription-token-refresh)
  (`expiresAt` / `last_refresh`), so a token refreshed on one executor propagates
  as the authoritative copy. **The freshness fields live inside the encrypted
  payload the blind server cannot read, so LWW is NOT resolved from HTTP `mtime`
  or any server clock** (clock skew between executors could let an older token
  overwrite a newer one). Instead every write carries a small **plaintext,
  authenticated freshness envelope** — `{object_id, expiresAt, last_refresh,
writer_version}` — that the `authorized_refresher` **Ed25519-signs** alongside
  the ciphertext. The server resolves the last-writer-wins comparison **blindly
  from the signed envelope** (rejecting a write whose `last_refresh` is older than
  the stored one), and clients re-verify the signature against the
  admin-signed membership chain before accepting the winner. The envelope reveals
  only expiry/refresh timestamps, never credential contents.
- **Transport.** `ah-rest-client` with `AuthMethod::Bearer`; sync runs on `ah
login`, on demand via `ah credentials sync`, and on a background interval in the
  daemon. SSE pushes invalidations so executors pick up refreshed tokens promptly.
- **Audit.** Reuses the `auth_success`/`auth_failure` audit machinery already in
  `ah-rest-server`, extended with vault-metadata events (device enrolled/revoked,
  member added/removed, secret version rewrapped, refresher write). Contents are
  never logged; only attributable metadata.

### Hosted vault storage

The vault-sync server stores three kinds of records: devices (per-device
wrapped UMKs and public keys), objects (versioned ciphertext) and team
directory entries (the members and refresher of a sharing team). Each record
has exactly one of the two owner kinds this spec defines: **a user** (the
personal vault) or **an organization** (a vault inside an org, whose team
directory belongs to a team in that org). The bearer token selects the vault:
a token with no organization claim reaches the caller's personal vault, a
token scoped to an organization reaches that organization's vault.

**Storage (implemented, Hosted-Tenant-Isolation Batch 9).** Each kind of
record is stored in **two relation families**, split by owner kind, and no row
has a NULL owner:

| Record            | Personal vault, keyed by `user_id`                                | Organization vault, `org_id NOT NULL`                                |
| ----------------- | ----------------------------------------------------------------- | -------------------------------------------------------------------- |
| devices           | `user_vault_devices`, unique `(user_id, device_id)`               | `vault_devices`, unique `(org_id, user_id, device_id)`               |
| objects           | `user_vault_objects`, unique `(user_id, object_id)`               | `vault_objects`, unique `(org_id, user_id, object_id)`               |
| directory entries | `user_vault_team_members`, unique `(user_id, team_id, member_id)` | `vault_team_members`, unique `(org_id, user_id, team_id, member_id)` |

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
  organization, as the membership chain requires; `team_id` is a column of the
  directory only (a shared object's team travels in its client-side envelope
  and in the PUT's advisory `team` field, which the server never stores).
- The request role holds SELECT and INSERT on all six relations, plus UPDATE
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
unexpired token is refused (`403`). Each audit row is written after the
request's transaction commits, in a transaction of its own signed for the
row's organization (the platform's system tenant for a personal-vault event,
an enforcement gap recorded in
[Hosted-Tenant-Isolation.md](Hosted-Tenant-Isolation.md#enforcement-gaps)),
so a failed audit write is logged without losing the committed vault write. A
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
   always fails, the commitment tag binds the ciphertext to its key, and Shamir
   _k_-of-_n_ reconstructs while _k−1_ reveals nothing. Plus known-answer vectors
   for TOTP (RFC 6238) and Argon2id.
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
