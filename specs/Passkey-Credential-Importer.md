<!-- cspell:ignore Bitwarden tmpfs mlock ramdisk -->

# Passkey Credential Importer

> **Status:** ✓ Approved 2026-11-18 by Zahary Karadjov, on the decisions below
> (§ Decisions 1-8). Nothing here is implemented yet; the operator wants a final
> read of the text before implementation starts. This spec feeds the pool of
> [VAR-AREQ3](Credentials-Management.md#var-areq3-an-accounts-pool-of-credentials-decides-which-accounts-are-admissible),
> whose decisions Q120-Q126 are approved (2026-11-16).

## Summary

An operator holds passkeys for the AI-provider accounts they use. This spec
adds an **importer** that moves the exportable passkeys into the Agent Harbor
vault as hard-factor credentials, and a **virtual authenticator** that uses a
vaulted passkey to complete a WebAuthn sign-in unattended. A sign-in
that completes this way mints a fresh Codex or ChatGPT session. That session is
a new rotation family, so it becomes a new pool member under Q124 (a pool grows
only by sign-in).

Three rules govern the whole design:

1. **No LLM context.** Passkey private-key material never passes through any
   agent or model context. It moves only machine to machine: source, then vault,
   then authenticator.
2. **Default off.** The product ships with the importer and the unattended
   sign-in disabled. An operator enables them per deployment, and per provider,
   in their personal configuration.
3. **The vault is the one place.** A vaulted passkey follows the vault sync and
   held-entry rules of
   [Vault-Account-Registry.md](Vault-Account-Registry.md) and
   [VAR-AREQ1](Credentials-Management.md#var-areq1-every-account-the-fleet-uses-is-managed-and-observed-in-the-vault).

## Caveat: which passkeys can be imported

Not every passkey can be exported. The importer covers only the exportable ones:

| Passkey kind                                                                         | Where it lives               | Exportable?                                            | Covered here?                |
| ------------------------------------------------------------------------------------ | ---------------------------- | ------------------------------------------------------ | ---------------------------- |
| Password-manager passkey (Bitwarden, and others that export)                         | the manager's vault          | yes, the manager exports the key material              | **yes, the workable source** |
| Software-backed browser passkey (browser-native store, where the browser exposes it) | the browser profile          | only where the browser allows export                   | **only where exportable**    |
| Platform passkey bound to hardware (Touch ID, a TPM, a secure enclave)               | the device's secure hardware | **no**, the key cannot leave the hardware              | **no; not importable**       |
| Synced platform passkey (iCloud Keychain, Google Password Manager platform passkey)  | the platform's sync service  | **generally no**, the platform does not export the key | **no; not importable**       |

A platform passkey marked "not importable" is not a failure of the importer. Its
key never leaves the hardware or the platform service, so no software can copy
it. For such an account AH explains the limitation and proposes a guided menu of
enrollments that the provider supports (§ Decisions 4). It does not fall back to
one hardcoded path.

Bitwarden is the workable source for the operator's accounts. The `bw` CLI
returns a login item's passkeys in a `login.fido2Credentials` array whose
`keyValue` holds the private key. Community reports indicate that a JSON vault
export carries the same array, but one report says an export came back with the
array empty. The importer therefore never uses the bulk export (§ Decisions 6).

## Source

The importer reads passkeys from a named source. Each source is a separate
adapter behind one interface (`PasskeySource`), so the vault and the
authenticator do not depend on the source.

- **Bitwarden adapter.** Reads the login items that have a non-empty
  `fido2Credentials` array, one item at a time through the `bw` CLI item query.
  It never uses `bw export` (§ Decisions 6). The unlock is interactive per run
  (§ Decisions 1). The `bw` child inherits no terminal and no session: its
  stdin is closed and its stdout and stderr are pipes only the importer reads,
  so an item's key material reaches the importer's memory and nothing else. A
  failed query is reported by its step and exit status, never with the
  child's output.
- **Browser-native adapter (software-backed only).** Reads a browser's own
  passkey store only where the browser exposes it for export. It is off by
  default and needs its own decision, because no browser offers a stable export
  API for this.
- **Import file adapter.** Reads a file the operator produced, for a source the
  adapters do not cover. The file is treated as secret material: the importer
  reads it once, seals it, and deletes the plaintext copy at the end of the run
  (§ Decisions 7 on staging and deletion).

Each adapter yields a `PasskeyRecord` with: the relying-party id (`rpId`), the
credential id, the user handle and user name (for display only), the signing
algorithm and curve, the private key (secret), and the signature counter.

### Staging of key material (§ Decisions 7)

Key material is staged in a RAM-backed directory while the importer runs:

- **Preferred: tmpfs.** On Linux the importer stages in `/dev/shm` or another
  mounted tmpfs, so the plaintext never reaches a disk or a backup.
- **macOS.** There is no native tmpfs. The importer uses a RAM disk the operator
  creates, or the fallback below.
- **Fallback: best-effort delete and a loud warning.** When no RAM-backed
  directory is available, the importer stages on disk, deletes the file at the
  end of the run, and prints a warning that the deletion is best effort.

Caveats the implementation must state to the operator:

- tmpfs pages can be written to swap. Swap must be off or encrypted, or the
  staging buffer must be locked in memory (`mlock`). The importer checks what it
  can and warns when it cannot confirm either.
- A RAM disk or tmpfs does not stop a copy made by a backup agent that runs
  while the import is in progress.

## Sink: the vault, as a hard-factor credential

A passkey is a long-lived **signing key**, not a rotating token family. It is
stored as a hard factor of the account it signs into, in the same sense as the
TOTP seed and the AH-managed soft passkey of
[Hard-Credential-Enrollment-and-Transfer.md § 1.1](Hard-Credential-Enrollment-and-Transfer.md#11-principle-warm-soft-credentials-first-optional-hard-credentials-for-unattended-renewal).

- **One vault object, syncable.** The passkey is one sealed vault object. It
  syncs like any hard factor: an authorized device that has unlocked the vault
  may obtain it, temporarily, for one sign-in, and keeps no copy afterwards
  (§ Decisions 3). The import writes no plaintext copy anywhere except the
  staging of § Source → Staging of key material, which it deletes at the end of
  the run.
- **Single-holder session.** The rule that stays single-holder is the session.
  A provider session minted by a passkey sign-in is one rotation family with one
  holder, as any rotating credential is (CRED-AREQ6, Q84). It is never copied
  to a second device.
- **Vault object.** Sealed with the `ah-vault` stack
  (XChaCha20-Poly1305, commitment tag, the wrapped key of the vault), under a
  kind-scoped object name. The plaintext never reaches a registry file, a log, a
  status output or a list output.
- **Held-entry rule.** The passkey is a credential of the account, listed on
  every enrolled device with `secret: not here` until an authorized device
  obtains it from the vault for a sign-in. A passkey import never creates a
  second vault copy.
- **Removal.** `remove` deletes the vault copy only (§ Decisions 8). It does not
  remove the passkey from the provider; the operator does that in the provider's
  security settings.

## Use: unattended sign-in through a vault-backed virtual authenticator

The sign-in that uses a vaulted passkey is an automated WebAuthn assertion. The
proposal is a **vault-backed virtual FIDO authenticator**: a component that
answers a browser's WebAuthn request by signing with the passkey it holds in the
vault, the way a hardware token would.

- **Where it runs.** On any authorized device that has unlocked the vault, in
  the same process that drives the automated browser login. The browser is
  driven over CDP, as the existing soft-passkey driver already does
  ([`ah-authenticator` `SoftTokenCredential`](../crates/ah-authenticator/src/webauthn_soft.rs)).
  The authenticator reads the key only inside that process, for one assertion.
- **Origin check.** The authenticator signs only for the origin and `rpId` the
  imported record names. A request for another origin is refused before any key
  is read. The existing `SoftTokenAssertionSigner::with_origin` is the seam.
- **Counter.** A device signs with an imported passkey only while it holds
  that passkey's **signing lease** at the hub: one holder at a time, an expiry
  of `vault.passkey.lease-ttl` (default 60 s), and a fencing number that grows
  with every grant. The hub keeps, with the lease, the last counter returned
  under it. The holder reads the counter at the vault's latest revision, signs
  with the next value, writes that value back to the vault under the lease, and
  returns it to the hub with the release, all before the assertion is returned.
  The vault keeps the highest counter it has stored and checks the lease's
  fencing number on every write-back, so a late write from a holder whose lease
  has expired is rejected and cannot lower the counter or replace a newer value.
  A failed write, a lost or expired lease, a fencing number older than the
  hub's, or a vault replica whose counter is behind the hub's last counter
  refuses the assertion. So two devices never sign with the same counter value,
  and the counter a relying party sees never goes back. Unattended passkey
  sign-in therefore needs the hub reachable; without it the sign-in falls back
  to the human.
- **Zero counter, per provider.** Where a probe shows that a provider's
  relying party accepts a zero counter after a non-zero one (WebAuthn allows
  an authenticator that implements no counter), the operator may set that
  provider to sign with counter 0. Such a provider's assertions take no
  signing lease. Every other provider uses the lease.
- **Result.** A completed sign-in mints a fresh provider session. That session
  is a new rotation family, and the credential it yields is recorded as a new
  pool member under Q124 (a pool grows only by sign-in). It is never a copy of
  an existing member.
- **Scope.** Used only to renew or mint a session of the account the passkey
  belongs to, and only when the account's policy allows an unattended sign-in
  (the autonomy setting of the existing hard-credential design).
- **Self-test.** Before an enabled provider's first unattended use, and on each
  run of `ah credentials passkey self-test`, AH runs a short first-run check of
  its own automated WebAuthn flow against the provider's sign-in page. The check
  validates AH's code path only. It does not prove that the provider accepts
  passkey sign-in (§ Decisions 5).

## Hard constraint: no key material in any LLM context

Passkey private-key material never enters an agent or model context: not a
prompt, not a tool result, not a transcript, not a log line an agent reads.

- **Machine path only.** The importer and the authenticator are non-interactive
  commands in the `ah credentials` family. They do not print the key, return it
  in JSON output, or take it as a command-line argument (an argument is visible
  in process lists).
- **No agent-visible output.** Their stdout and stderr carry the account name,
  the `rpId`, and counts. They never carry `keyValue`, the credential's private
  bytes, or a decrypted object.
- **Refusal by default.** An agent that runs the importer through a tool is
  refused when the deployment has not enabled it (§ Policy). The refusal names
  the configuration key; it never names the key material.
- **Tests.** Each test that runs the importer or the authenticator asserts that
  stdout, stderr, the JSON output and the logs contain no byte of the test
  passkey's private key. A mutation that prints the key must fail that test.

## Policy: default off, enabled per deployment and per provider

- **Import key.** `credentials.passkey-import` in the user configuration, with
  `enabled = false` by default.
- **Unattended key, per provider.** `credentials.passkey-unattended.<provider>`
  enables the virtual authenticator for one provider, also off by default. It is
  set per provider, never as one universal switch. The two keys are independent:
  an operator may import passkeys and keep every sign-in human.
- **Provider support.** A provider's key applies only where the provider supports
  passkey sign-in. The operator has confirmed `chatgpt` (§ Decisions 5). Other
  providers, such as `claude`, are not assumed to support it, so their keys stay
  off until the operator enables them after a self-test.
- **Enabling.** Only the operator's personal configuration enables either key.
  The product's shipped defaults do not. The configuration layers of
  [Configuration.md](Configuration.md) decide where a deployment sets them, and a
  project configuration cannot turn them on for a user who did not.
- **Per account.** Each imported passkey carries a per-account allow flag, set at
  import time, so that enabling the importer does not enable every account.

## Provider linkage: the Codex session comes from ChatGPT/OpenAI

Verified 2026-11-18 against the Codex source clone at `third-party/codex`
(commit `79a19cbb30`):

- **Issuer.** Codex signs in at `https://auth.openai.com`
  (`codex-rs/login/src/server.rs:77`, `DEFAULT_ISSUER`). It exchanges the code at
  `…/oauth/token` (`server.rs:708`).
- **Account id.** The ChatGPT account id comes from the `id_token` claim
  `https://api.openai.com/auth` (`codex-rs/login/src/token_data.rs:92,124`). The
  same id is sent as the `ChatGPT-Account-ID` header on model calls
  (`codex-rs/model-provider/src/auth.rs:106`).
- **Stored session.** `auth.json` holds `tokens` with the `id_token`,
  `access_token`, `refresh_token` and account id
  (`codex-rs/login/src/auth/storage.rs:49-57`). This is the rotation family a
  passkey sign-in mints.
- **Passkey.** The Codex source has no WebAuthn or passkey code. Passkey sign-in
  reaches Codex only through the OpenAI sign-in page that Codex's browser flow
  opens. That page is the one the operator confirmed accepts a passkey
  (§ Decisions 5). The source check does not verify the page's behaviour.

This linkage is why `chatgpt` is the first enabled provider: a passkey sign-in
on the ChatGPT account mints the Codex session that the VAR-AREQ3 pool counts.

## Decisions (operator)

1. **Bitwarden unlock: interactive, per run (2026-11-17).** The operator unlocks
   the Bitwarden vault at each import run. The session key lives in memory for
   that run only. AH stores no Bitwarden secret: no API key in the keyring, no
   stored session. The Bitwarden SDK path is not used in the first version.
2. **Cadence: one-time import, manually re-runnable (2026-11-17).** Each passkey
   is imported once. The operator may re-run the importer by hand to resync, and
   each run is a deliberate act. There is no scheduled or periodic re-import.
3. **Authenticator: no passkey-specific device restriction (2026-11-17).** A
   passkey is a syncable hard factor. Any authorized device that has unlocked the
   vault obtains it temporarily for one sign-in and keeps no copy. Only the minted
   provider session is single-holder (§ Sink). The operator noted that restricting
   which device may use a vault credential is a general vault capability, not a
   passkey special case. It is recorded as a separate candidate feature in
   `issues/2026-11-17-a-vault-credential-has-no-per-device-access-policy.org`, and
   this spec does not depend on it.
4. **Non-importable platform passkeys: explain and propose a menu (2026-11-17).**
   For an account whose passkey cannot be imported (§ Caveat), AH explains the
   limitation and proposes the enrollments the provider supports. The menu is per
   provider and per support, and the operator picks from it. The options are: a
   soft passkey (an AH-managed credential, enrolled through its own flow), TOTP,
   and email forwarding. There is no single hardcoded fallback.
5. **Provider passkey sign-in is per provider (2026-11-18).** Passkey sign-in is
   enabled per provider, keeping the existing per-provider `keepSignedIn` shape. It
   is not a universal switch, and the earlier wording that dropped the
   provider-capability gate is superseded. `chatgpt` (OpenAI) is confirmed by the
   operator and enabled. It is the account the Codex session mints from, so it
   covers the VAR-AREQ3 pool path (§ Provider linkage). Other providers, such as
   Anthropic/Claude, are not assumed to support passkey login. For them the importer
   and the virtual authenticator apply only where the provider supports it, and
   their per-provider config stays off by default. AH keeps a lightweight first-run
   self-test of its own automated WebAuthn flow for each enabled provider. It
   validates AH's code path, not the provider's support.
6. **Bitwarden read path (2026-11-18).** The importer reads `fido2Credentials`
   through the `bw` CLI item query, never the bulk export. On every run it refuses
   loudly if the field is empty for an item the operator selected, rather than
   reporting no passkeys. The operator checks one real item before the first
   import.
7. **Import key staging (2026-11-18).** Key material is staged in tmpfs (`/dev/shm`
   or a mounted RAM disk) when one is available, so it never reaches a disk or a
   backup. When none is available, the importer falls back to a best-effort delete
   and prints a loud warning. The caveats are in § Source.
8. **Passkey removal (2026-11-18).** `remove` deletes the vault copy only. The
   operator removes the passkey at the provider.
9. **Counter ordering: a signing lease at the hub (2026-12-04).** Devices that
   share a passkey order their counter updates through the hub's signing lease
   (§ Use, Counter). A zero counter is allowed per provider where a probe shows
   the relying party accepts it. The wording of the two bullets in § Use is
   Proposed.

## Relation to the pool

An imported passkey does not add a pool member by itself. It lets an account
mint a new member by a sign-in (Q124), and the account's admission then counts
that member (Q120). Dispatch is unchanged (Q121): the selection spec chooses the
account, and a member's refresh token stays on its holder.
