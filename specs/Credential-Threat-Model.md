<!-- cspell:words LUKS exfiltrate exfiltrates Yubi YubiKey ykman ahsec -->

# Credential Threat Model — vault, sync relay and executors

Status: Draft (2026-10-13). Applies to the credential vault
([Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md)), the OSS
blind relay, and executors enrolled per [Self-Hosted-Fleet.md](Self-Hosted-Fleet.md).
It decides which protections the product must offer and which are left to the
deployment.

## 1. Assets

| Asset                                                                                               | Value to an attacker                                                                                                           | Lifetime / revocation                                                 |
| --------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------- |
| Long-lived issued tokens (e.g. Claude setup-tokens, scope `user:inference`)                         | Free inference on the user's subscriptions; exhausting usage limits. Not account takeover                                      | ~1 year; revocable in the provider account                            |
| OAuth logins (rotating: Codex/ChatGPT, Claude Code, `grok login`; non-rotating: Gemini/Google, agy) | Session-level access to provider features the CLI uses                                                                         | Rotating, or (Google) until revoked or unused for 6 months; revocable |
| Hard credentials (TOTP seeds, soft-passkeys)                                                        | **Account takeover** together with a password, or alone (passkey)                                                              | Until removed from the account                                        |
| Vault passphrase                                                                                    | With the device's `umk.json`, decrypts every vault object                                                                      | Until rotated                                                         |
| `vault/umk.json` on each enrolled device (2SKD Secret Key + wrapped UMK + device keys)              | With the passphrase, everything; without it, nothing (Argon2id)                                                                | Per device                                                            |
| Server API key (OSS)                                                                                | Read, overwrite or delete **ciphertext** on the relay (rollback, deletion); enroll executors                                   | Until rotated on the server                                           |
| A REST task's own LLM API key (`llmProvider.apiKey`)                                                | Inference on the provider account the task named                                                                               | The session's lifetime (control 14)                                   |
| An AWS provisioner credential (an IAM user's access key, or a Roles Anywhere certificate and key)   | Can only ask for sessions of the provisioner role, and (static key) rotate itself; the role is bounded by the account contract | Until rotated (control 16); revocable in IAM                          |

Hard credentials raise the stakes from inference abuse to losing accounts:
controls that are optional for issued tokens are required before the product
lets a user enroll a hard credential.

## 2. Threats

### T1 — Device stolen while powered off

Full-disk encryption (FileVault, LUKS, BitLocker) leaves the thief ciphertext.
The product relies on it and does not duplicate it; documentation tells users
to verify it on every executor.

### T2 — Device stolen while asleep or locked; T3 — while unlocked

Memory attacks on a locked modern laptop are expensive; an unlocked session
exposes whatever it can read. Accepted; mitigated by short auto-lock.

### T4 — Malicious code running as the user — the dominant threat

Supply-chain compromise, a trojan or a poisoned dependency running as the user
can read every file the user can, regardless of disk encryption.

- **T4a smash-and-grab:** a one-shot payload sweeps well-known paths and
  exfiltrates. Defense: no plaintext secrets in files. An OS-keystore item with
  an app-bound access list is not readable by another program without a
  visible prompt.
- **T4b persistent/targeted:** the keystore trusts the program's code identity
  (on macOS the designated requirement: Team ID + identifier for a signed
  binary, the exact code hash for an unsigned one), not its path, so replacing
  `ah` is not silent. The realistic routes go **through** the trusted `ah`:
  1. **Confused deputy:** run the real `ah` with arguments that make it use the
     secret — `ah agent start --account X` hands credentials to a child process.
  2. **Code injection:** builds without hardened runtime and library validation
     accept `DYLD_INSERT_LIBRARIES` (macOS) or similar; anything `ah` executes
     (agent CLIs on `PATH`, hooks, plugins) is a foothold.
  3. **Prompt fatigue:** unsigned builds change their code hash on every build,
     so access prompts become routine.
  4. **After release:** a token placed in an agent's environment or a projected
     file is readable by any same-user process that can read those.
- **T4c screen capture:** malware running as the user can capture the screen
  and OCR it. On Windows and X11 this needs no permission; on macOS it needs
  the Screen Recording permission, and on Wayland a portal consent, which
  malware can obtain by social engineering. Anything Agent Harbor displays is
  therefore extractable. Defense is not secrecy of the display but cost:
  display charged to read budgets, masking lifted only for the life of a
  step-up grant, audit of clipboard copies, and capture exclusion of
  secret-revealing windows as friction
  ([Sensitive-Data-Sources.md § Display is disclosure](Sensitive-Data-Sources.md#display-is-disclosure)).

### T5 — Autonomous agents with the user's privileges

A prompt-injected agent running unsandboxed is a T4a adversary with a shell.
Sandbox profiles must be able to hide the credential store, the vault and
keystore-adjacent files from agents.

### T6 — Compromise of the hub host or the network path

Through the relay an attacker gets ciphertext only (`umk.json` never leaves the
devices) and can delete or roll back objects. The API key travels as a bearer
header: on an unencrypted network path it can be captured. A hub host that also
runs untrusted workloads (CI) should not hold user secrets beyond what the hub
needs.

### T7 — One shared key for all clients

A single API key used by every client means one compromised client forces
rotating it everywhere.

## 3. Controls the product provides or must provide

1. **Encrypted-at-rest credentials with keystore-backed unlock** — the existing
   `os-keychain` / `tpm` / `passkey` unlock backends, plus launching
   encrypted-at-rest accounts through the unlocked vault, so no plaintext
   tokens are needed on disk and routine use needs no password (T4a, T5).
2. **Signed release builds with hardened runtime and library validation** on
   macOS (and Authenticode on Windows): stable code identity for the keystore,
   no library injection (T4b-2, T4b-3).
3. **Never hand bearer tokens to agent processes where avoidable: a
   token-injecting proxy** (`llm-api-proxy`) adds the token on the agent's
   outbound requests (T4b-1, T4b-4).
4. **Non-exportable keys (key custody adapters):** TPM 2.0, YubiKey (FIDO2
   `hmac-secret`/PRF for vault unlock, PIV for signing, OATH so TOTP seeds stay
   on the key), PKCS#11 smart cards, Secure Enclave. The device performs the
   operation; the secret never reaches the application.
5. **Per-device authentication to the hub** instead of a shared API key: device
   keys (from 4) for mTLS or signed requests, revocable per device (T6, T7).
   Until then, the server supports multiple named API keys so each client can
   have its own.
6. **Listener binding and TLS** for the OSS server so the API key need not
   cross untrusted networks in clear text (T6).
7. **Sandbox profiles that hide credential directories** from agents (T5).
8. **Relay integrity:** clients detect version rollback or deletion of vault
   objects (T6), object by object, against the versions the relay acknowledged
   (`ah_vault_sync_client::integrity` and `::floors`).
   In format 2 the version, object id and tombstone flag a client
   checks are bound into each object by its AEAD
   ([object binding](Platform-Login-and-Credential-Sync.md#object-binding)), so
   the relay cannot relabel an old ciphertext above the floor. Format 2 is not
   yet used by `ah-vault`
   ([issue](../issues/2026-12-10-vault-objects-are-sealed-and-synced-without-the-format-2-object-binding.org)):
   until it is, vault objects are written in format 1, which binds none of
   them.
   - **The floor.** A relay's versions only grow: a write must present the
     stored version plus one, and the relay has no route that deletes an
     object. So the version a relay acknowledged for an object (a put it stored
     at the version asked for, or a copy a pull installed; the sync ledger
     records it as `synced_version`) is that relay's **floor** for the object.
     Each device keeps its floors in `vault/relay-floors.json` under an
     exclusive lock, and a sync pass only raises them: an answer that arrives
     after another pass recorded a newer version is dropped.
   - **Refusal per object.** A listing or a fetch that presents an object below
     its floor is a rollback, and one that leaves out an object with a floor
     (or answers `404` for it) is a deletion. That object is refused: nothing
     from the answer is installed or recorded, nothing is uploaded over it, and
     its local copy, ledger entry and floor stay. A put the relay stores over a
     base below the floor (it had lost the acknowledged version) is reported
     the same way, and a put acknowledged at another version than the one
     asked for is not recorded. Each refusal is a typed alert in the pass
     report (`SyncReport::relay_integrity`) and an error in the log; the other
     objects sync as usual, and a caller that fails closed turns the alerts
     into an error (`SyncReport::ensure_relay_integrity`).
   - **A sealed tombstone is the only legitimate deletion.** An account is
     removed from every device by sealing a deletion tombstone at the object's
     next version
     ([Credential-Minting-and-Sync.md § Deleting an account across devices](Credential-Minting-and-Sync.md#deleting-an-account-across-devices)).
     The relay cannot forge one, and nothing in the protocol removes an object
     from the relay, so an acknowledged object that disappears is never a
     legitimate deletion.
   - **Ledgers without a floor store.** A vault synced before floors were kept
     per relay has no `relay-floors.json`. Its first pass creates it from the
     ledger: each `synced_version` becomes a floor of the relay vault that pass
     talks to. An object whose ledger entry has no `synced_version` (a ledger
     written before that field existed) has no floor until a relay
     acknowledges it.
   - **The explicit reset.** A relay that really lost data (reset, replaced or
     restored from a backup) is synced again only after the user accepts the
     loss of the alerted objects (`VaultSyncClient::accept_relay_loss`). Their
     floors at that relay vault are dropped under the store's lock, and the
     next pass reconciles them: the local copy is uploaded again, or the
     relay's copy wins the conflict resolution. No sync pass drops a floor.
     The ledger never goes back: the upload walks the relay's counter back up
     to the version the ledger acknowledged, storing the current copy at each
     version, before it records anything, and a relay copy below that version
     wins only on its content, taken as a local write and stored above it. So
     the older genuine copies a relay kept or restored end below the new
     floor ([which version is bound](Platform-Login-and-Credential-Sync.md#object-binding)).
     Residual: with the floors dropped, the relay picks which of the genuine
     copies it holds a conflict compares with the device's own (any version,
     in format 2 only one that opens under the version it is served at), and
     that copy wins if its content is the fresher by the freshness rules (its
     own timestamps, which a device with a skewed clock may have set ahead):
     such an older genuine copy comes back once, as a local write above the
     acknowledged version.
     A pass spends a bounded number of puts on such walks; an object whose
     walk the budget cuts short is reported as pending and goes on in the
     next pass, so a ledger a format-1 relay inflated keeps one object from
     uploading, never a pass from ending.
   - **The key is the configuration.** Floors are kept per **configured relay
     vault**: the server origin and the vault the client's local configuration
     names (by default the tenant the transport is configured to send). Token
     claims, headers and anything else the relay sends are never part of the
     key: the platform issues and renews the token, so a relay that could
     change the key could give itself empty floors. The org (`tenant_id`, else
     `org_id`) and the user (`sub`) the token names are recorded with the
     floors on the first pass, and compared on every pass after it. A token
     that names another identity refuses the whole pass before anything is
     pushed or pulled (`SyncError::RelayIdentityChanged`, naming the changed
     claims and the objects the relay's listing contradicts), and the floors
     are kept. Only the user's explicit acceptance
     (`VaultSyncClient::accept_relay_identity`) records the new identity, and
     the floors still apply after it. What a relay says about itself in its
     answers (that it was reset, or serves another vault) is not read. Only a
     configuration change, to another configured server or vault, starts fresh
     floors, for the relay vault it names; its first pass reports it
     (`SyncReport::fresh_relay`), and the floors left behind apply again when
     the configuration returns to them.
   - **Switching back.** A put asks for the version after the one this relay
     vault last acknowledged, with that version as its base, never the local
     ledger version, which counts local writes and which another relay's
     counter may have set. After the
     vault synced with another relay, a push back on the first one whose base
     is older than what that relay holds now is refused as stale (`409`) and
     goes through conflict resolution, so it never overwrites another device's
     newer copy; a relay vault whose floor is below the version the ledger
     acknowledged is walked up to it first, as after an accepted loss. In
     format 2 the copy a put sends is bound to the version it
     asks for: a copy whose file records another version is re-bound to it
     first, without its plaintext
     ([which version is bound](Platform-Login-and-Credential-Sync.md#object-binding)).
   - **Open limits.**
     - _Per device, trust on first use._ Floors and the recorded token identity
       are kept per device and start empty: on a new device, on a device that
       lost its floor store, and for a newly configured relay vault, the first
       pass trusts which objects the relay holds then, and at which versions.
       In format 2 it never trusts their labels, and a new device takes the
       vault's format from the marker its approving device sealed into the
       enrollment grant for it, then from the objects that open, never from
       its missing marker
       ([a new device's first pass](Platform-Login-and-Credential-Sync.md#object-binding)).
       A grant without the marker is refused while
       `ENROLLMENT_FORMAT_MARKER_REQUIRED` is on (the default, so that a
       stripped marker fails closed; whether it stays on is the owner's
       decision, still pending). No device compares its floors with another
       device's; consistency across devices is an open design decision for
       the operator.
     - _Versions are not authenticated in format 1, and no vault is in
       format 2 yet._ A personal object in format 2 binds its vault, object
       id, version and tombstone flag
       ([object binding](Platform-Login-and-Credential-Sync.md#object-binding)):
       the sync client installs a pulled copy only once it opened under the
       version the listing named, and refuses one that does not as a relay
       integrity alert. But no `ah` command runs the migration step yet, so
       every vault is in format 1, and shared and handover objects stay in
       format 1 after the step. In format 1 the AEAD binds neither the
       object id nor the version: a relay can present an old ciphertext
       under a version at or above the floor, or under another object id,
       and no floor detects it. The readers of relay objects in `ah-cli` do
       not go through the client's checked readers yet. Rollback, relabel
       and replay stay open until an `ah` command runs the step and shared
       and handover objects are in format 2.
     - _Pulling back._ A pull installs a copy listed above the local ledger
       version without comparing freshness. The ledger version never goes
       back, but in format 1 a relay labels its copies as it likes, so back
       on a relay after syncing with another, a pull can still replace a
       fresher local copy with that relay's copy listed above it; the
       fresher one stays on the other relay.
     - _The CLI._ `ah credentials sync` and the daemon report an identity
       refusal as the error it is, but do not yet list the alerts of a pass,
       fail closed on them, or offer the two acceptances, so an object refused
       there stays refused until they do.
9. **Gate before hard credentials:** 1, 3, 5 and 7 available before the product
   enrolls TOTP seeds or passkeys; option to require user presence (Touch ID,
   security-key touch) for releasing them.
10. **Executors hold no user REST credential.** An enrolled executor
    authenticates its own calls to the hub with what its enrollment provides.
    Its recording upload uses a token the hub issues over the executor's
    SVID-authenticated fleet connection, scoped to the recording routes of one
    session the hub placed on that executor and valid for an hour
    ([Self-Hosted-Fleet.md](Self-Hosted-Fleet.md) §3.5). A compromised
    executor can therefore append to the recordings of its own sessions, but
    reaches no other route and no other session, and copying its token
    elsewhere is worth at most an hour of that (T4, T6, T7).
11. **Display is disclosure.** The UIs charge displayed content to the read
    budget, show secrets unmasked only while a step-up grant lives, audit
    clipboard copies, and exclude secret-revealing windows from screen capture
    where the OS supports it (T4c;
    [Sensitive-Data-Sources.md § Display is disclosure](Sensitive-Data-Sources.md#display-is-disclosure)). The screen activity archive excludes Agent Harbor windows by default
    so it cannot carry their content past these controls.
12. **Device enrollment through a relay that cannot approve.** A device joins the
    vault only when an already-enrolled device wraps the vault key to it after the
    operator typed the joining screen's fingerprint. The hub's enrollment relay
    carries two opaque documents (a request of public keys and a grant of
    ciphertext), holds no key and has no approve action; each side re-verifies
    what it receives. A relay can therefore delay or drop an enrollment, and
    cannot add a device to the vault or read it: the approver wraps the key to the
    keys whose fingerprint the operator typed, recomputed from the request. What
    the joining side cannot check by itself is _which vault_ answered: a relay
    could answer a request with a grant from a vault of its own making, whose
    signature verifies against its own identity key. `--vault-fingerprint` (the
    value `device list` shows on a trusted device) makes the joiner refuse such a
    grant; without it the join prints the vault fingerprint for the operator to
    compare, and the relay is trusted to that extent (it is the user's own
    server)
    ([Self-Hosted-Fleet.md §3.6.1](Self-Hosted-Fleet.md#361-enrolling-a-device-into-an-existing-vault-g2); T6).
13. **Credentials reach a remote executor sealed for it.** A launching device
    seals a setup token for the executor's vault device; the hub, its database
    and its logs carry the envelope and can neither open nor forge it, and the
    executor holds the token in plaintext only in the agent's environment for the
    run. The residual risk is a hub that is itself malicious and replays the
    envelope within its ten-minute lifetime in a session of its own choosing; the
    hub is the user's own server. The executor daemon must hold
    `AH_VAULT_PASSPHRASE` to open the envelope (its device key is sealed under
    the passphrase-derived key), so that passphrase is part of the executor
    host's trust boundary and is withheld from the agent processes it starts
    ([Self-Hosted-Fleet.md
    §3.6.5](Self-Hosted-Fleet.md#365-launcher-projection-to-a-remote-executor);
    T6).
14. **A session's own LLM credential at rest only in the vault.** A REST task may
    name its own LLM provider with a configured API key. The server seals that
    key in the vault when it creates the session, as a **session credential**:
    - the same per-secret DEK envelope as every vault object;
    - local to the device and never recorded in the sync ledger, so it is never
      pushed to the relay;
    - scoped to the one session (`session/<id>/llm`).

    The session's record stores the provider's endpoint, style and model but
    never the key, so the database, its logs and the REST API carry no key (T4a).
    A relaunch after a server restart is the only reader: it unlocks the vault
    (`AH_VAULT_PASSPHRASE` or the OS keystore, as the endpoint brokers do), opens
    the key and locks the vault again. A vault that does not unlock, or holds no
    entry for the session, refuses the relaunch with the reason; the server
    never launches without the key or with another credential.

    The entry is removed when the session completes, fails (including a launch
    refused before it started), is cancelled or is deleted. A Dormant session
    (`stopped`, `paused`) keeps it. The removal is made where every status
    write passes, the server's session lifecycle journal: its observer
    forgets the entry on a terminal status or a removal, whichever path wrote
    it (a REST update, the status the session's recorder publishes, a
    deletion). When the server starts it also forgets the entry of every
    session that is gone or has ended (ended while it was down, or by another
    process). A server stopped between a session's terminal status event and
    its row leaves the row `running`; at the next start the row takes the end
    its event log names before running rows are made Dormant
    (`ah_rest_server::startup_reconciliation`), so that entry is forgotten
    too. The residual exposure is the key in the
    agent's environment for the run, as for every released token (T4b-4)
    ([Session-Lifecycle.md](Session-Lifecycle.md) § Resume / Continuation).

15. **No child inherits Agent Harbor's own secrets.** A process that `ah` starts
    for an agent, a browser, a tool or a plugin inherits no `AH_*` variable
    whose name holds a secret word (`ah_proc_contain::server_secrets`), and
    none of the other names that list keeps. This holds for every launch: one
    a server or daemon makes, and a foreground `ah agent start` or `ah <agent>`
    run from a shell that exported `AH_VAULT_PASSPHRASE` or
    `AH_VAULT_PASSPHRASE_FILE` for unattended unlock. `ah` itself still reads
    them; a launch that needs a value is handed it on a one-shot descriptor
    ([Self-Hosted-Fleet.md](Self-Hosted-Fleet.md) § What a server-launched `ah`
    receives) (T4b-4, T5).

16. **Credential isolation for the AWS provisioner.** The long-lived material of
    an `aws-provisioner` credential (a static access key, or a Roles Anywhere
    certificate's private key) exists only in the vault and, for the duration
    of one minting, in the memory of the process that mints a session
    ([Cloud-VM-AWS-Account-Contract.md](Cloud-VM-AWS-Account-Contract.md),
    AWC-AREQ2). It is sealed like every vault object (control 1) and:
    - is signed with in-process, never handed to a child process, an
      environment variable or a file: a launch's `RunInstances` and every
      later call are signed with a one-hour STS session that is named after
      the launch and narrowed by a session policy to the launch's own run
      tag, so a stolen session token touches no other run's resources (T4b-4);
    - never reaches user-data, a guest, a log line, the session's files, the
      run's resource ledger or Terraform state: the Extras injector and the
      endpoint brokers refuse the kind, and a launch's output (the ledger file
      included) is scanned for the key and its secret half in the tests that
      guard this control;
    - belongs to an IAM user (or certificate role) that can only assume the
      provisioner role and rotate its own key, so what a thief of the vault
      entry gains is bounded by the provisioner role, the permission boundary
      and the budget guard of the contract, and ends when the key is rotated
      (`ah credentials aws rotate`, or at mint time once the key is older than
      `credential.rotate_after_days`: the replacement is verified and stored
      before the old key is deleted, and a failed rotation keeps the old key).
