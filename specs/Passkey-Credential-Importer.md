<!-- cspell:ignore Bitwarden -->

# Passkey Credential Importer

> **Status:** ☐ Proposed, pending operator review. Nothing here is implemented.
> The operator decides the open questions in § Open Questions before any
> implementation starts. This spec feeds the pool of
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
it. Such an account keeps its existing sign-in path: a human sign-in, or a
non-passkey factor (TOTP, email) that a hard credential already covers
([Hard-Credential-Enrollment-and-Transfer.md](Hard-Credential-Enrollment-and-Transfer.md)).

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
  project adopts it. The unlock step is an open question (§ Open Questions 1).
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

- **One holder.** A passkey's private key has one holder at a time, as a
  rotating credential does (CRED-AREQ6, Q84). It is never copied to a second
  device's file, because two devices that could each sign with the same key
  would be two authenticators for one identity. Its sealed object is readable
  only on its holder.
- **Vault object.** Sealed with the `ah-vault` stack
  (XChaCha20-Poly1305, commitment tag, the wrapped key of the vault), under a
  kind-scoped object name. The plaintext never reaches a registry file, a log, a
  status output or a list output.
- **Held-entry rule.** Other devices see the account's passkey as a held entry
  (its holder, its state, `secret: not here`), exactly as they see any
  single-holder login (VAR-AREQ1). The secret moves only by a handover to a new
  holder, and a passkey import never creates a second copy.
- **Removal.** `remove` of an imported passkey deletes the sealed object on its
  holder and writes a deletion tombstone that the other devices apply. It does
  not remove the passkey from the provider; that is a separate step the
  operator takes in the provider's security settings.

## Use: unattended sign-in through a vault-backed virtual authenticator

The sign-in that uses a vaulted passkey is an automated WebAuthn assertion. The
proposal is a **vault-backed virtual FIDO authenticator**: a component that
answers a browser's WebAuthn request by signing with the passkey it holds in the
vault, the way a hardware token would.

- **Where it runs.** On the holder device, in the same process that drives the
  automated browser login. The browser is driven over CDP, as the existing
  soft-passkey driver already does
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

## Open Questions

These are the decisions the operator needs to make before implementation. Each
states the options and the recommendation.

1. **How the importer unlocks Bitwarden.** The `bw` CLI needs the vault unlocked
   (a master password, an API-key login, or a session key that `bw unlock`
   returns). Options: (a) an interactive unlock at each run, with the session key
   kept in memory for that run only; (b) an API-key login with the key in the
   system keyring; (c) the Bitwarden SDK, which avoids the CLI's plaintext
   session output. _Recommendation:_ (a) for a first version, because it keeps
   the master secret out of AH's storage; revisit (c) when the SDK path is clear.
2. **One-time import or periodic re-import.** Options: (a) a one-time import per
   passkey, with removal handled by `remove`; (b) a periodic re-import that picks
   up passkeys added to Bitwarden later. _Recommendation:_ (a). A periodic import
   would copy every new key without a decision each time, which the operator
   should approve per passkey.
3. **Where the authenticator runs.** Options: (a) on the holder device only, in
   the driving process (as in § Use); (b) on the proxy host, for passkeys whose
   holder is the proxy. _Recommendation:_ (a), with (b) only if the holder is the
   proxy, so that a passkey never moves to serve another host.
4. **Platform-passkey accounts.** A platform passkey cannot be imported (§ Caveat),
   so the account needs another path. Options: (a) a human sign-in, with no
   unattended renewal; (b) a non-passkey hard factor (TOTP, email) if the
   provider offers one; (c) a passkey enrolled as an AH-managed soft passkey,
   which is a different credential and must be enrolled through its own flow.
   _Recommendation:_ (a) or (b) by provider; (c) is out of scope here.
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
