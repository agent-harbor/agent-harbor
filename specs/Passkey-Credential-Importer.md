<!-- cspell:ignore Bitwarden -->

# Passkey Credential Importer

> **Status:** ☐ Proposed. Nothing here is implemented. The operator decided
> open questions 1-4 on 2026-11-17 (§ Decisions); questions 5-8 remain open
> (§ Open Questions). This spec feeds the pool of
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
   sign-in disabled. An operator enables them per deployment in their personal
   configuration.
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
array empty, so the importer must verify the field on each run instead of
trusting the export format.

## Source

The importer reads passkeys from a named source. Each source is a separate
adapter behind one interface (`PasskeySource`), so the vault and the
authenticator do not depend on the source.

- **Bitwarden adapter.** Reads the login items that have a non-empty
  `fido2Credentials` array. It uses the `bw` CLI, or the Bitwarden SDK if the
  project adopts it. The unlock step is decided (§ Decisions 1).
- **Browser-native adapter (software-backed only).** Reads a browser's own
  passkey store only where the browser exposes it for export. It is off by
  default and needs its own decision, because no browser offers a stable export
  API for this.
- **Import file adapter.** Reads a file the operator produced, for a source the
  adapters do not cover. The file is treated as secret material: the importer
  reads it once, seals it, and deletes the plaintext copy at the end of the run
  (a secure delete is best effort; the spec says so, and the file's location is
  the operator's responsibility).

Each adapter yields a `PasskeyRecord` with: the relying-party id (`rpId`), the
credential id, the user handle and user name (for display only), the signing
algorithm and curve, the private key (secret), and the signature counter.

## Sink: the vault, as a hard-factor credential

A passkey is a long-lived **signing key**, not a rotating token family. It is
stored as a hard factor of the account it signs into, in the same sense as the
TOTP seed and the AH-managed soft passkey of
[Hard-Credential-Enrollment-and-Transfer.md § 1.1](Hard-Credential-Enrollment-and-Transfer.md#11-principle-warm-soft-credentials-first-optional-hard-credentials-for-unattended-renewal).

- **One vault object, syncable.** The passkey is one sealed vault object. It
  syncs like any hard factor: an authorized device that has unlocked the vault
  may obtain it, temporarily, for one sign-in, and keeps no copy afterwards
  (§ Decisions 3). The import never writes a plaintext copy anywhere.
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
- **Removal.** `remove` of an imported passkey deletes the sealed object and
  writes a deletion tombstone that the other devices apply. It does not remove
  the passkey from the provider; that is a separate step the operator takes in
  the provider's security settings.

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
- **Counter.** Each assertion advances the stored signature counter, and the
  advanced value is written back to the vault before the assertion is returned.
  A failed write refuses the assertion.
- **Result.** A completed sign-in mints a fresh provider session. That session
  is a new rotation family, and the credential it yields is recorded as a new
  pool member under Q124 (a pool grows only by sign-in). It is never a copy of
  an existing member.
- **Scope.** Used only to renew or mint a session of the account the passkey
  belongs to, and only when the account's policy allows an unattended sign-in
  (the autonomy setting of the existing hard-credential design).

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

## Policy: default off, enabled per deployment

- **Configuration key.** `credentials.passkey-import` in the user configuration,
  with `enabled = false` by default. A separate key,
  `credentials.passkey-unattended`, enables the virtual authenticator, also off
  by default. The two are independent: an operator may import passkeys and keep
  every sign-in human.
- **Enabling.** Only the operator's personal configuration enables either key.
  The product's shipped defaults do not. The configuration layers of
  [Configuration.md](Configuration.md) decide where a deployment sets them, and a
  project configuration cannot turn them on for a user who did not.
- **Per account.** Each imported passkey carries a per-account allow flag, set at
  import time, so that enabling the importer does not enable every account.

## Decisions (operator, 2026-11-17)

1. **Bitwarden unlock: interactive, per run.** The operator unlocks the Bitwarden
   vault at each import run. The session key lives in memory for that run only.
   AH stores no Bitwarden secret: no API key in the keyring, no stored session.
   The Bitwarden SDK path is not used in the first version.
2. **Cadence: one-time import, manually re-runnable.** Each passkey is imported
   once. The operator may re-run the importer by hand to resync, and each run is
   a deliberate act. There is no scheduled or periodic re-import.
3. **Authenticator: no passkey-specific device restriction.** A passkey is a
   syncable hard factor. Any authorized device that has unlocked the vault
   obtains it temporarily for one sign-in and keeps no copy. Only the minted
   provider session is single-holder (§ Sink). The operator noted that
   restricting which device may use a vault credential is a general vault
   capability, not a passkey special case. It is recorded as a separate
   candidate feature in the specs repository's issues, and this spec does not
   depend on it.
4. **Non-importable platform passkeys: explain and propose a menu.** For an
   account whose passkey cannot be imported (§ Caveat), AH explains the
   limitation and proposes the enrollments the provider supports. The menu is
   per provider and per support, and the operator picks from it. The options are:
   a soft passkey (an AH-managed credential, enrolled through its own flow),
   TOTP, and email forwarding. There is no single hardcoded fallback.

## Open Questions

These remain undecided. Each states the options and the recommendation.

5. **Whether providers accept a passkey sign-in for a session.** The existing
   hard-credential design withholds `passkey` from the Codex/ChatGPT
   `keepSignedIn` methods until a live check confirms it. This importer does not
   change that: the feature stays off for a provider until the live check passes.
   The operator must decide whether to run that check.
6. **Bitwarden export reliability.** A community report says a JSON export came
   back with an empty `fido2Credentials` array for an item that has a passkey.
   Options: (a) read the field through the `bw` CLI item query, not the export;
   (b) verify the field on each run and refuse an empty result loudly. _Recommendation:_
   (a) plus (b). The operator should check a real item before the first import.
7. **Secure delete of an import file.** An import file holds secret material. The
   spec says the importer deletes it best-effort, but a copy can remain on disk or
   in a backup. Options: (a) require the operator to delete the file, and the
   importer only warns; (b) the importer refuses a file outside a directory the
   operator names. _Recommendation:_ (a) plus a warning, because the importer
   cannot promise a secure delete on every filesystem.
8. **Passkey removal at the provider.** `remove` deletes the vault copy but not the
   passkey at the provider. Options: (a) leave the provider step to the operator
   (as proposed); (b) an AH command that opens the provider's settings (a
   human-in-the-loop step, not unattended). _Recommendation:_ (a).

## Relation to the pool

An imported passkey does not add a pool member by itself. It lets an account
mint a new member by a sign-in (Q124), and the account's admission then counts
that member (Q120). Dispatch is unchanged (Q121): the selection spec chooses the
account, and a member's refresh token stays on its holder.
