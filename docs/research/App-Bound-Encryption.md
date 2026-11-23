<!-- cspell:words DPAPI CNG KSP Infostealers infostealers infostealer AppContainer MSIX Authenticode Yama pidfd systemd creds cryptenroll VTL LSAIso PPL ELAM HVCI VBS ChromeKatz xaitax DBSC securityd cdhash Henze KeySteal libsecret KWallet keyctl tpmrm unseals PCRs ptrace Landlock AMFI dyld APPB snovvcrash PRF YubiKey Argon2id UMK RUK aabston ciphertexts Novick exfiltrates Chainbreaker ECIES policypcr CRYPTPROTECT TESTSIGNING -->

# App-Bound Encryption: how an OS can bind a secret to one application

> **Status:** Research, 2026-11-23. Non-normative. Requested by the operator
> after the Windows v20 cookie question (browser-assisted export, Q1–Q5). It
> informs [Sensitive Store Key Custody](../../specs/Sensitive-Store-Key-Custody.md),
> [Credential Threat Model](../../specs/Credential-Threat-Model.md) and the
> history store's key storage
> ([Encrypted Chat History Database § Key storage](../../specs/Encrypted-Chat-History-Database.md#key-storage)).
> This file lives with the private repository's research notes because it
> cites internal Vault design; nothing public links here.

## The question

> Does it rely on OS or hardware facilities somehow to be able to prevent
> other processes from executing the same code that Chrome executes to decode
> the App-Bound encryption? We are trying to solve a similar problem in Agent
> Harbor for protecting our Vault and session history.

## Short answer

**Chrome's App-Bound Encryption uses no hardware facility and no code-signing
check.** No TPM, no Protected Process Light, no enclave, no Authenticode
verification of the caller. It uses exactly two OS facilities:

1. **A privilege boundary.** The cookie key is wrapped with the **SYSTEM**
   account's DPAPI key, which only a process running as SYSTEM can unwrap. An
   ordinary process of the user cannot run "the same code Chrome runs",
   because Chrome does not run that code either: Chrome asks a Windows service
   running as SYSTEM (the elevation service) to unwrap the key over COM.
2. **A check of the caller's executable path.** The service records the path
   of the program that encrypted the key and, on decryption, compares it with
   the path of the program that is asking. Only a program at Chrome's
   install path gets the key back.

What actually stops another process is therefore: **it cannot become SYSTEM
without administrator rights, and it cannot be `chrome.exe` at Chrome's
install path without starting Chrome and injecting code into it.** Windows
does not stop a process from injecting into another process of the same user,
so the second step is open to any same-user malware. Google says so: the
design aims to force infostealers to become administrators or inject into
Chrome, which is noisier and easier for anti-virus software to detect, not to
make them fail. Public tools, and by press reports commercial infostealers,
adopted injection within weeks of the release. One implementation flaw (the
2025 "C4 Bomb" padding oracle, § 1.6) even let a non-admin process strip the
SYSTEM layer without injecting at all.

The general lesson for Agent Harbor: binding a secret to an application needs
**two** properties at once, and Chrome has only a weak form of the first:

| Property             | Question it answers                                     | Chrome ABE                        | macOS Keychain                                   |
| -------------------- | ------------------------------------------------------- | --------------------------------- | ------------------------------------------------ |
| **Caller identity**  | Is the program asking really the trusted program?       | Executable path only              | Code signature (designated requirement, team ID) |
| **Caller integrity** | Is the trusted program still running only its own code? | Not protected (injection is open) | Hardened runtime, library validation, SIP, AMFI  |

macOS has both and therefore gives real app binding to ordinary signed
applications. Windows and Linux have neither for ordinary applications, so
everything built there (Chrome included) gets its strength from a privilege
boundary (a separate account or SYSTEM) plus a caller check, and is beaten by
injection into the trusted program or by administrator rights. Only
hardware-isolated execution (a VBS enclave on Windows, the Secure Enclave on
Macs, a TPM, a remote holder) survives an administrator, and only for the
keys and code it holds.

## 1. Chrome's App-Bound Encryption on Windows

### 1.1 Before: DPAPI (`v10` cookies)

Chrome encrypts cookie values (and, later, passwords and other `OSCrypt`
data) with AES-256-GCM under one key per profile directory. That key is stored
in the `Local State` file as `os_crypt.encrypted_key`, protected with
**DPAPI** (`CryptProtectData`). DPAPI ties the ciphertext to the user's logon
credentials, so any process running as the same user can call
`CryptUnprotectData` on it
([Microsoft: CryptProtectData](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata)).
An infostealer needed no privileges: read `Local State`, call DPAPI, decrypt
the `Cookies` SQLite database. Values encrypted this way carry the prefix
`v10`.

### 1.2 The design (Chrome 127, July 2024)

Google announced App-Bound Encryption in
[Improving the security of Chrome cookies on Windows](https://security.googleblog.com/2024/07/improving-security-of-chrome-cookies-on.html)
(30 July 2024; attributed to Will Harris of the Chrome security team in press
coverage) and shipped it for cookies in Chrome 127. Values
encrypted under the new key carry the prefix `v20`.

The parts:

- **The elevation service** (`elevation_service.exe`, source
  [`chrome/elevation_service/`](https://source.chromium.org/chromium/chromium/src/+/main:chrome/elevation_service/)),
  a Windows service running as **SYSTEM**. Only a system-level
  (per-machine) install can register it: when the browser finds no service
  (support level `kNotSystemLevel`) it fails with "No service. No App-Bound
  APIs are available"
  ([`app_bound_encryption_provider_win.cc`](https://chromium.googlesource.com/chromium/src/+/main/chrome/browser/os_crypt/app_bound_encryption_provider_win.cc)).
  That per-user installs therefore have no ABE follows from this branch; the
  exact install-type check in `app_bound_encryption_win.cc` was not quoted.
  The service predates ABE: it was written to let a non-elevated Chrome
  trigger elevated recovery tasks. ABE added two methods to its COM interface
  `IElevator`: `EncryptData` and `DecryptData`
  ([`elevator.cc`](https://source.chromium.org/chromium/chromium/src/+/main:chrome/elevation_service/elevator.cc)).
- **Encryption** (`EncryptData`, called by the browser when it creates a new
  app-bound key):
  1. The service impersonates the COM client ("validation should always be
     done using caller impersonation token") and determines the calling
     process's executable path with `QueryFullProcessImageNameW`
     ([`caller_validation.cc`](https://chromium.googlesource.com/chromium/src/+/main/chrome/elevation_service/caller_validation.cc)).
     How it obtains the client's process id was not confirmed.
  2. It prepends validation data (the protection level and the caller's
     path, length-prefixed) to the plaintext.
  3. Still impersonating the caller, it encrypts the result with the
     **user's** DPAPI key; then, as itself, it encrypts that again with the
     **SYSTEM** DPAPI key. The stored blob is
     `SYSTEM-DPAPI(user-DPAPI(validation ‖ key))`.
  4. The browser stores the result base64-encoded in `Local State` as
     `os_crypt.app_bound_encrypted_key`, with the prefix `APPB`.
- **Decryption** (`DecryptData`): the service removes the SYSTEM layer,
  then the user layer (impersonating the caller), takes the validation
  data and compares the recorded path with the path of the process that is
  asking now. If they differ the call fails with a validation error; if they
  match the service returns the 32-byte AES-256-GCM key, and from then on
  the **browser holds the plaintext key in its own memory** and decrypts
  cookies itself.
- **Protection levels** (`ProtectionLevel`, checked in `caller_validation.cc`):
  `PROTECTION_NONE` (always passes), `PROTECTION_PATH_VALIDATION_OLD`
  (no longer supported), `PROTECTION_PATH_VALIDATION` (the path check), and
  `PROTECTION_PATH_VALIDATION_WITH_ISOLATION` (the path check plus a check
  of an isolation attribute on the caller's token). `PROTECTION_MAX` is an
  upper bound, not a mode. The path check is a byte-for-byte comparison of
  the normalized paths (`ValidatePath`); there is no signature check.

The two DPAPI layers serve different purposes. The **user** layer keeps the
blob bound to this user on this machine, so the SYSTEM service cannot be used
by one user to open another user's key. The **SYSTEM** layer is what keeps
the user's own processes out: only SYSTEM can remove it, and SYSTEM is the
elevation service, which applies the path check.

### 1.3 Hardening added later

- **Additional key layers (Chrome 133–137).** Researchers who decrypt `v20`
  offline report that later versions wrap the key further: an intermediate
  layer with a key embedded in the elevation service (from about Chrome 133),
  and from Chrome 137 a layer that uses a key in the Windows **CNG Microsoft
  Software Key Storage Provider**
  ([aabston: Chrome v20 offline decryption](https://aabston.github.io/posts/chrome-v20-offline-decryption/)).
  These layers are not documented by Google, and their exact construction
  (the flag byte that selects them, the algorithms) could not be verified
  from primary sources. They change what an _offline_ attacker with SYSTEM
  rights must reproduce; they do not change the caller check, and a CNG
  software-KSP key is usable by its owner account (SYSTEM), not bound to the
  elevation service's code.
- **A second interface.** Comments on public decryption tools report that
  Chrome 144 added an `IElevator2` interface and broke the old direct COM
  call, which still worked against Edge (unverified beyond those reports).
- **A fix for the padding oracle** described in § 1.6 (C4 Bomb), shipped
  disabled by default in 2025 according to the researchers.

### 1.4 The browser's own restrictions

Chrome adds two restrictions inside the browser, both relevant to driving the
installed browser instead of attacking it:

- **Default profile directory only.** The browser uses (and can decrypt with)
  the app-bound key only when it runs with the default user data directory;
  elsewhere the provider reports the key as unavailable before it calls the
  elevation service
  ([`app_bound_encryption_provider_win.cc`](https://chromium.googlesource.com/chromium/src/+/HEAD/chrome/browser/os_crypt/app_bound_encryption_provider_win.cc),
  `IsUsingDefaultDataDirectory()`). A copied profile therefore cannot read its
  `v20` values even in the genuine browser.
- **No remote debugging of the default profile (Chrome 136).**
  `--remote-debugging-port` and `--remote-debugging-pipe` are ignored when
  Chrome runs on its default data directory, so the DevTools protocol cannot
  be used to read decrypted cookies from the real profile
  ([Chrome for Developers: changes to remote debugging switches](https://developer.chrome.com/blog/remote-debugging-port)).
  Google gives the same reason: a non-default directory uses a different key.

### 1.5 What it relies on, and what it does not

| Facility                             | Used?                                                                                            |
| ------------------------------------ | ------------------------------------------------------------------------------------------------ |
| DPAPI, user context                  | Yes: binds the blob to the user                                                                  |
| DPAPI, SYSTEM context                | Yes: the privilege boundary that keeps same-user processes out                                   |
| A SYSTEM Windows service and COM     | Yes: the only party that can remove the SYSTEM layer, and the place where the caller is checked  |
| Caller executable path               | Yes: the only check of the caller's identity                                                     |
| Authenticode signature of the caller | No: `caller_validation.cc` compares paths only                                                   |
| Protected Process Light for Chrome   | No: PPL is reserved for Microsoft and anti-malware vendors (§ 3.3)                               |
| A token isolation attribute          | Only at `PROTECTION_PATH_VALIDATION_WITH_ISOLATION`; it is not process protection                |
| TPM, VBS enclave, Credential Guard   | No for ABE. Device Bound Session Credentials (§ 1.7) use the TPM, but that is a separate feature |

### 1.6 Known bypasses

| Route                                           | Privileges needed          | How                                                                                                                                                                                                                                         | Source                                                                                                                                                                           |
| ----------------------------------------------- | -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Inject into the browser**                     | **None beyond the user's** | Start the browser suspended (or open a running one), inject a payload that calls `IElevator::DecryptData` from inside the process at the valid path; the service validates and returns the key                                              | [xaitax/Chrome-App-Bound-Encryption-Decryption](https://github.com/xaitax/Chrome-App-Bound-Encryption-Decryption) (Chrome, Brave, Edge, Avast)                                   |
| **Administrator or SYSTEM**                     | Admin                      | Run as SYSTEM (for example with a token taken from a SYSTEM process), remove the SYSTEM DPAPI layer directly, impersonate the user for the user layer; no call to the service, so no path check                                             | [snovvcrash: v20 decryption PoC](https://gist.github.com/snovvcrash/caded55a318bbefcb6cc9ee30e82f824); [aabston](https://aabston.github.io/posts/chrome-v20-offline-decryption/) |
| **C4 Bomb: padding oracle on the SYSTEM layer** | **None beyond the user's** | Feed modified ciphertexts to the elevation service and tell padding errors from other errors through the Windows event log; recovers the SYSTEM-layer plaintext in about 16 hours. CVE-2025-34091, CyberArk Labs (Ari Novick), 30 June 2025 | [CyberArk: C4 Bomb](https://www.cyberark.com/resources/threat-research/c4-bomb-blowing-up-chromes-appbound-cookie-encryption)                                                    |
| **Copy the browser binary elsewhere**           | None                       | Fails: the path differs. Placing code _at_ the install path needs write access to `Program Files`, i.e. admin                                                                                                                               | `caller_validation.cc`                                                                                                                                                           |
| **Remote debugging of the real profile**        | None                       | Start the browser with `--remote-debugging-port` and read cookies through the DevTools protocol. Closed in Chrome 136 for the default profile                                                                                               | [Chrome for Developers](https://developer.chrome.com/blog/remote-debugging-port)                                                                                                 |
| **Read the browser's memory**                   | None beyond the user's     | Open the browser's network service process and scan its memory for decrypted cookies (tools such as ChromeKatz). Same-user processes may open each other's memory on Windows                                                                | Not verified against a primary source in this pass                                                                                                                               |
| **Disable it by policy**                        | Admin (policy write)       | `ApplicationBoundEncryptionEnabled = false` makes the browser write `v10` again                                                                                                                                                             | [Chrome Enterprise policy list](https://chromeenterprise.google/policies/#ApplicationBoundEncryptionEnabled)                                                                     |

Commercial infostealers were widely reported to have adopted injection or
elevation within weeks of the release (press coverage; not verified against
a primary source here). That outcome matches the design's stated goal: the
theft still works, but it now needs a technique that endpoint security
products detect.

Two of these routes deserve emphasis:

- **Injection needs no privilege**, because Windows lets a process open
  another process of the same user with full access unless the target is a
  protected process. ABE's caller check therefore authenticates the _file_
  the process was started from, not the code running in it.
- **C4 Bomb** shows that a broker which decrypts attacker-supplied
  ciphertext is an oracle. A broker must authenticate ciphertext before it
  decrypts (an AEAD, not raw DPAPI output with padding), and must not
  report distinguishable errors.

### 1.7 Device Bound Session Credentials: where the TPM does come in

Device Bound Session Credentials (DBSC) bind a _session_ rather than encrypt
a file: the browser creates a key pair held by the **TPM** on Windows, the
server binds the session to its public key, and short-lived cookies are
refreshed only with a signature from that key. A stolen cookie stops working
at its next refresh. It is available on Windows from Chrome 145–146 (2026)
([Chrome for Developers: DBSC on Windows](https://developer.chrome.com/blog/dbsc-windows-announcement),
[Google Security Blog, April 2026](https://security.googleblog.com/2026/04/protecting-cookies-with-device-bound.html)).
DBSC is the hardware answer that ABE is not: malware that injects into the
browser can still use the key while it runs there, but it cannot carry the
session to another machine. It needs a server that takes part.

### 1.8 Edge, Brave and other Chromium browsers

ABE lives in Chromium, so Chromium-based browsers ship their own elevation
service with the same scheme; the public decryption tools handle Chrome,
Brave, Edge and Avast Secure Browser the same way
([xaitax](https://github.com/xaitax/Chrome-App-Bound-Encryption-Decryption)).
The enterprise policy and the roaming-profile limitation apply equally: the
key is bound to the machine, so Google notes ABE does not work for profiles
that roam between machines.

## 2. The general model

"App-bound encryption" is any scheme in which a secret is released only to a
chosen program, not to everything that runs as the user. Every scheme has to
answer three questions, and the answers determine what it resists.

### 2.1 Who decides, and on what evidence

| Model                                        | Who holds the key                                         | How the caller is identified                                                            | Examples                                                                              |
| -------------------------------------------- | --------------------------------------------------------- | --------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------- |
| **A. User-bound only**                       | The OS, for the user                                      | Not at all: every process of the user qualifies                                         | DPAPI, Windows Credential Manager, Secret Service, kernel user keyring, a `0600` file |
| **B. OS-attested code identity**             | The OS key store                                          | The kernel or a system daemon reads the caller's code signature                         | macOS Keychain ACLs and access groups, Android Keystore, iOS                          |
| **C. Privileged broker with a caller check** | A service under another account (SYSTEM, a dedicated uid) | The broker inspects the peer process (path, signature, package identity)                | Chrome's elevation service, Agent Harbor's Linux broker proof of concept (SDS13)      |
| **D. Hardware-isolated key or code**         | A TPM, Secure Enclave, VBS enclave, smart card            | Whoever can talk to the device and satisfy its policy (PIN, touch, PCRs, enclave logic) | Secure Enclave keys, TPM-sealed secrets, Windows Hello, VBS enclaves, YubiKey PRF     |
| **E. Remote holder**                         | Another machine                                           | A device-bound key the client OS restricts to the app, or remote attestation            | A phone or old laptop as key holder, a confidential VM, Chrome's DBSC server side     |

Model D on its own identifies **no application**: a TPM unseals for any
process that can open the device and satisfy the policy, and a smart card
answers anyone who has the PIN. Hardware adds non-exportability (the key
cannot be copied off the machine) and survives an administrator for the key
material itself, but it must be combined with B or C to say which program may
use the key. VBS enclaves are the exception: the enclave's own signed code
becomes the identity (§ 3.3).

### 2.2 Caller identity is not enough: caller integrity

A check of the caller is worth only as much as the guarantee that the
trusted program is running its own code. The routes around a correct identity
check are the same on every platform:

- **Code injection or debugging**: `ptrace` or `/proc/<pid>/mem` on Linux,
  `task_for_pid` and `DYLD_INSERT_LIBRARIES` on macOS,
  `WriteProcessMemory`/`CreateRemoteThread` and DLL search-order hijacking on
  Windows.
- **Turning the trusted program into an interpreter**: remote debugging
  ports, `ELECTRON_RUN_AS_NODE`, the Node inspector, plugin and extension
  directories, a user-writable configuration that is really code.
- **The confused deputy**: running the trusted program, unmodified, with
  inputs that make it hand over the secret or act with it.
- **Driving the UI**: synthetic input and accessibility APIs clicking
  "reveal" or "export".

Only macOS stops the first two for ordinary signed applications (hardened
runtime, library validation, SIP; § 3.1). Windows stops them only for
protected processes, which third parties cannot create (§ 3.3), and Linux
only partly (Yama, a separate uid, an LSM; § 3.2). No platform stops the last
two by key custody: they need application-level controls (grants, budgets,
step-up on a trusted input surface, audit).

### 2.3 Releasing the key versus answering queries

Chrome's broker **releases** the key: after one successful call the browser,
and anything injected into it, holds the 32-byte cookie key and can decrypt
every cookie offline, forever. A broker that **never releases** the key and
instead answers bounded queries (decrypt this one item, search these terms)
turns a one-time compromise of the client into a rate-limited one that the
broker can count, budget and audit. This is the shape Agent Harbor's
[Sensitive Store Key Custody § Tier 1](../../specs/Sensitive-Store-Key-Custody.md#tier-1-no-kernel-code)
already chose; it is the most important difference between a design that
copies ABE and one that improves on it.

### 2.4 Threat classes used below

| Class                     | Meaning                                                                                                          |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------- |
| **U1 smash-and-grab**     | Same-user malware that sweeps files and calls user-level APIs (DPAPI, Secret Service) once and exfiltrates (T4a) |
| **U2 targeted same-user** | Same-user malware that adapts to the product: injects into it, drives it, waits (T4b)                            |
| **A admin or root**       | Malware with administrator or root rights, or the user's password captured through a fake prompt                 |
| **P1 powered-off device** | A stolen disk, backup or image (T1)                                                                              |
| **P2 running device**     | Physical access to a locked or unlocked machine (T2, T3)                                                         |

The T-numbers are those of [Credential Threat Model § 2](../../specs/Credential-Threat-Model.md#2-threats).

## 3. Platform facilities

### 3.1 macOS: code identity checked by the OS

macOS is the one desktop platform where an ordinary application can bind a
secret to itself, because the OS both checks the caller's code signature and
protects the signed process from same-user tampering.

- **File-based keychain (login keychain).** Each item carries an access
  control list naming trusted applications by their code-signing
  **designated requirement** (for a Developer ID app, its bundle identifier
  and Team ID; for an ad-hoc-signed binary, its exact cdhash). `securityd`
  evaluates the requirement against the calling process; any other
  application gets a dialog the user must answer ("Allow", "Always Allow",
  "Deny"). Items are also kept in a partition named after the creator's
  team or cdhash; the caller must satisfy both the access list and the
  partition list
  ([Apple: access control lists](https://developer.apple.com/documentation/security/access-control-lists),
  [Apple Platform Security: Keychain data protection](https://support.apple.com/guide/security/keychain-data-protection-secb0694df1a/web),
  [Apple developer forums: ACL and partition list](https://developer.apple.com/forums/thread/845980);
  Agent Harbor's analysis in
  [Remote LLM Proxy Trust § Keychain access after an upgrade](../../specs/Remote-LLM-Proxy-Trust.md#keychain-access-after-an-upgrade)).
  Weak points: the dialog can be social-engineered and "Always Allow" is
  sticky (adding an application to the list asks for the keychain password
  since macOS 10.13.1); anyone with the user's password can decrypt
  `login.keychain-db` offline
  ([Chainbreaker](https://github.com/n0fate/chainbreaker)); and past bugs let
  same-user code read items without a prompt (Linus Henze's KeySteal,
  February 2019,
  [BleepingComputer](https://www.bleepingcomputer.com/news/security/researcher-declines-to-share-zero-day-macos-keychain-exploit-with-apple/);
  that CVE-2019-8526 is its fix was not verified).
- **Data-protection keychain** (`kSecUseDataProtectionKeychain`, the iOS
  model). No per-item application list: access is by **keychain access
  group**, taken from the caller's signed entitlements and prefixed with its
  Team ID, so only apps of the same team that claim the group can read the
  item, with no dialog; `securityd` enforces it from the code signature
  ([Apple: sharing access to keychain items](https://developer.apple.com/documentation/security/sharing-access-to-keychain-items-among-a-collection-of-apps)).
  `keychain-access-groups` is a restricted entitlement that a provisioning
  profile must authorize "so other developers can't impersonate your app",
  so an ad-hoc-signed binary cannot use it, and a standalone executable must
  be wrapped in an app-like bundle to carry a profile
  ([TN3125](https://developer.apple.com/documentation/technotes/tn3125-inside-code-signing-provisioning-profiles)).
- **Secure Enclave keys** (`kSecAttrTokenIDSecureEnclave`). A P-256 private
  key generated in and never leaving the Secure Enclave; the app holds only a
  handle, usable by its own access group, optionally gated by an access
  control (`userPresence`, `biometryCurrentSet`, `devicePasscode`). Data is
  protected by ECIES to the key's public half, so decrypting needs the
  enclave, and with an access control, the user's touch. The access control
  is evaluated inside the Secure Enclave, while _which application_ may use
  the key is enforced by `securityd` through the access group
  ([Apple: protecting keys with the Secure Enclave](https://developer.apple.com/documentation/security/protecting-keys-with-the-secure-enclave)).
- **Caller integrity.** The **hardened runtime** refuses `task_for_pid` from
  other processes unless the target has the `get-task-allow` entitlement,
  ignores `DYLD_INSERT_LIBRARIES` and similar variables, and, with **library
  validation**, loads only libraries signed by Apple or the same team. System
  Integrity Protection and AMFI keep even root from patching signed system
  processes
  ([Apple: hardened runtime](https://developer.apple.com/documentation/security/hardened-runtime);
  the `allow-dyld-environment-variables`, `disable-library-validation` and
  `debugger` entitlements under
  [Apple: entitlements](https://developer.apple.com/documentation/bundleresources/entitlements/)).
  This is what makes a code-identity check meaningful: the process that
  passed the check is still running only its own code.
- **App data protection** (macOS 14). Before an application reads another
  developer's app data container, macOS asks the user; same-team apps are
  allowed by default, apps with Full Disk Access are not asked, and the
  permission lasts until the app quits
  ([WWDC23: What's new in privacy](https://developer.apple.com/videos/play/wwdc2023/10053/)).
  It covers app containers, not arbitrary directories such as
  `~/.local/share` where a non-sandboxed CLI keeps its data. **App
  Management** (macOS 13) separately stops applications from modifying other
  apps' bundles
  ([WWDC22](https://developer.apple.com/videos/play/wwdc2022/10096/)).

What remains open on macOS: the confused deputy, UI driving (with the
Accessibility permission), and root, which can, for example, read memory of
processes not protected by SIP.

### 3.2 Linux: user identity, plus what a separate uid can add

Linux has no OS service that binds a secret to an executable for ordinary
applications.

- **Kernel key retention service** (`keyctl`). Keys live in keyrings
  (thread, process, session, user, persistent) and carry permissions for
  possessor, user, group and other. Any process of the same uid can search
  the user keyring, so this is model A; keys are also lost at reboot
  ([kernel: key retention service](https://docs.kernel.org/security/keys/core.html),
  [user-keyring(7)](https://man7.org/linux/man-pages/man7/user-keyring.7.html):
  "shared by all processes with that UID").
  **Trusted and encrypted keys** keep a key sealed by the TPM (or another
  trust source) so user space sees only the blob; they bind to the TPM and
  optional PCRs, not to a program
  ([kernel: trusted and encrypted keys](https://docs.kernel.org/security/keys/trusted-encrypted.html)).
- **Secret Service** (GNOME Keyring, KWallet, KeePassXC through libsecret).
  A collection is unlocked as a whole, usually at login, and then any client
  on the user's session bus may read any item: the specification has no
  per-application access control
  ([Secret Service API](https://specifications.freedesktop.org/secret-service-spec/latest/)).
  GNOME's own position is that keeping secrets between applications in the
  same session would be security theater
  ([GNOME Keyring security philosophy](https://wiki.gnome.org/Projects/GnomeKeyring/SecurityPhilosophy));
  the report of this as CVE-2018-19358 is disputed on those grounds
  ([NVD](https://nvd.nist.gov/vuln/detail/CVE-2018-19358)). Flatpak apps
  reach secrets through a portal instead. Chrome on Linux keeps its `v11`
  password there ("Chrome Safe Storage") and uses a hard-coded password
  ("peanuts") for `v10` without one, which is why Linux Chrome cookies are as
  readable as Windows `v10`
  ([`os_crypt_linux.cc`](https://github.com/chromium/chromium/tree/140.0.7339.185/components/os_crypt/sync)). Agent Harbor's SDS13
  measurement confirmed the Secret Service hands an item to an arbitrary
  same-user process silently.
- **TPM 2.0 sealing** (`TPM2_PolicyPCR`, `tpm2-tools`,
  `systemd-cryptenroll`, `systemd-creds --tpm2-pcrs=`). The TPM releases a
  sealed secret only when the platform configuration registers match the
  policy, which ties it to **this machine in this boot state** (firmware,
  boot loader, Secure Boot keys). PCRs measure the boot chain, not the
  process that asks: any process that can open `/dev/tpmrm0` (root, group
  `tss`, by the tpm2-tss udev rule) unseals it once the machine has booted
  normally
  ([systemd-creds(1)](https://www.freedesktop.org/software/systemd/man/latest/systemd-creds.html),
  [systemd-cryptenroll(1)](https://www.freedesktop.org/software/systemd/man/latest/systemd-cryptenroll.html),
  [tpm2_policypcr(1)](https://tpm2-tools.readthedocs.io/en/latest/man/tpm2_policypcr.1/)).
  Sealing defends against a stolen disk; it does not pick an application.
- **systemd credentials** (`LoadCredentialEncrypted=`). Encrypted with a
  root-only host key and optionally the TPM; decrypted by the service manager
  into a unit's private credentials directory. The boundary is the unit's uid
  ([systemd.exec(5) § Credentials](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html#Credentials)).
  Since systemd 256, `systemd-creds --user` mixes the user's identity into
  the key, which scopes a credential to a user, still not to a program.
- **Caller integrity.** Yama `ptrace_scope` ≥ 1 limits `ptrace` to
  descendants, `PR_SET_DUMPABLE` = 0 keeps a process's `/proc/<pid>/mem`
  from the same user, and a different uid puts a process out of reach of
  the user's processes entirely
  ([Yama](https://www.kernel.org/doc/html/latest/admin-guide/LSM/Yama.html)).
  `LD_PRELOAD` is under the caller's control for any program it starts.
  SELinux, AppArmor or a BPF LSM can confine files and sockets by executable
  label, which is the only way to bind a resource to a program in the
  kernel; they need root to install. Landlock does not help here: it
  restricts only the process that enables it and its children
  ([Landlock](https://docs.kernel.org/userspace-api/landlock.html)).

The strongest Linux design is therefore model C: a broker under its own
uid that identifies its peer by pidfd and executable, as Agent Harbor's
SDS13 proof of concept does
([Sensitive Store Key Custody § Local custody](../../specs/Sensitive-Store-Key-Custody.md#local-custody-per-os-app-binding)),
optionally with a TPM-sealed key.

### 3.3 Windows: what exists beyond DPAPI

- **DPAPI** (`CryptProtectData`). Model A: bound to the user (or, with
  `CRYPTPROTECT_LOCAL_MACHINE`, to every user of the machine). The optional entropy
  parameter is a second secret the application must store somewhere, not an
  identity check
  ([Microsoft: CryptProtectData](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata)).
  **Credential Manager** (`CredWrite`), which `keyring_core` uses, stores its
  items under the user's DPAPI key with the same property.
- **DPAPI-NG / CNG DPAPI** (`NCryptProtectSecret`). Protection descriptors
  name who may decrypt: a SID or group (`SID=`), the local user or machine
  (`LOCAL=user`, `LOCAL=machine`), web credentials. Principals are accounts,
  not programs
  ([Microsoft: CNG DPAPI](https://learn.microsoft.com/en-us/windows/win32/seccng/cng-dpapi),
  [protection descriptors](https://learn.microsoft.com/en-us/windows/win32/seccng/protection-descriptors)).
- **CNG key isolation.** Private keys of the software key storage provider
  are held by the LSA key isolation service, so key bytes are not mapped into
  the application, but any process of the key's owner can _use_ the key. The
  **Microsoft Platform Crypto Provider** keeps keys in the TPM,
  non-exportable; again any process of the owner can use them
  ([Microsoft: key storage and retrieval](https://learn.microsoft.com/en-us/windows/win32/seccng/key-storage-and-retrieval)).
- **Protected Process Light (PPL).** A process protected at a signer level
  cannot be opened for memory access or injection by lower-level processes,
  administrators included. This is exactly the caller integrity Chrome lacks,
  and it is unavailable to ordinary vendors: anti-malware PPL needs an Early
  Launch Anti-Malware certificate from Microsoft's program
  ([Microsoft: protecting anti-malware services](https://learn.microsoft.com/en-us/windows/win32/services/protecting-anti-malware-services-)).
- **Credential Guard.** Moves NTLM hashes and Kerberos keys into `LSAIso`,
  an isolated process in virtualization-based security (VTL1), so even an
  administrator in the normal OS cannot read them. It protects Windows'
  own domain credentials, not application secrets; it is on by default on
  domain-joined Windows 11 22H2+ Enterprise and Education
  ([Microsoft: Credential Guard](https://learn.microsoft.com/en-us/windows/security/identity-protection/credential-guard/)).
- **VBS enclaves** (Windows 11 build 26100.2314 or later, Windows Server
  2025, with VBS and HVCI on). A third-party
  application can load a signed enclave DLL into a VTL1 enclave inside its own
  process; the enclave's memory is out of reach of the host process, of
  administrators and of the normal kernel, and the enclave can seal data to
  its own identity (`EnclaveSealData` with an identity policy). The key and
  the code that uses it then live where same-user and admin code cannot read
  them; only the enclave's chosen outputs reach the host. The enclave DLL
  must be signed with the enclave EKU, in production through a Trusted
  Signing "VBS enclave" certificate profile (test signing works in
  `TESTSIGNING` mode). Recall protects its data this way. The attestation
  API was not checked for this note
  ([Microsoft: VBS enclaves](https://learn.microsoft.com/en-us/windows/win32/trusted-execution/vbs-enclaves),
  [development guide](https://learn.microsoft.com/en-us/windows/win32/trusted-execution/vbs-enclaves-dev-guide),
  [EnclaveSealData](https://learn.microsoft.com/en-us/windows/win32/api/winenclaveapi/nf-winenclaveapi-enclavesealdata)).
- **Windows Hello** (`KeyCredentialManager`). Keys are created in the TPM
  (in software without one), each use needs a user gesture, and Microsoft
  states that "an application can never use the keys from another
  application"; this is the one documented per-application key binding on
  Windows. How the identity of an unpackaged desktop application is
  determined for it was not verified
  ([Microsoft: Windows Hello](https://learn.microsoft.com/en-us/windows/apps/develop/security/windows-hello)).
  Enhanced Sign-in Security runs face matching in VBS
  ([ESS](https://learn.microsoft.com/en-us/windows-hardware/design/device-experiences/windows-hello-enhanced-sign-in-security)).
  **Personal Data Encryption**, which bound files to Hello for Business, is
  now marked deprecated and scopes data per user, not per app
  ([PDE](https://learn.microsoft.com/en-us/windows/security/operating-system-security/data-protection/personal-data-encryption/)).
- **Packaged apps and AppContainer.** An AppContainer's identity combines
  the user and the app and isolates its files, processes and windows
  ([AppContainer isolation](https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-isolation)),
  but the isolation is one-way: "apps not running in an AppContainer (for
  example, regular Desktop apps) can access all the user's lockers" of
  `PasswordVault`
  ([PasswordVault](https://learn.microsoft.com/en-us/uwp/api/windows.security.credentials.passwordvault)),
  and `DataProtectionProvider` has no package-identity descriptor
  ([DataProtectionProvider](https://learn.microsoft.com/en-us/uwp/api/windows.security.cryptography.dataprotection.dataprotectionprovider)).
  Package identity therefore protects the user's other apps from the
  packaged app, not the packaged app's secrets from the user's other apps.
  Whether a daemon and CLI as Agent Harbor ships them gain anything is an
  open question in
  [Sensitive Store Key Custody](../../specs/Sensitive-Store-Key-Custody.md#open-questions).

Of these, only PPL (unavailable), Credential Guard (Windows' own secrets)
and VBS enclaves protect against code injection; only VBS enclaves are open
to third parties. Chrome uses none of them for ABE.

### 3.4 Summary across platforms

| Need                                 | macOS                                          | Windows                                                         | Linux                                                       |
| ------------------------------------ | ---------------------------------------------- | --------------------------------------------------------------- | ----------------------------------------------------------- |
| OS checks the caller's code identity | ✓ Keychain ACL, access groups                  | No (only a broker that checks Authenticode or package identity) | No (only a broker that checks the executable)               |
| OS protects the trusted process      | ✓ Hardened runtime, library validation, SIP    | Only PPL (not for vendors) or a VBS enclave                     | Partly: Yama, a separate uid, an LSM                        |
| Key never leaves hardware            | ✓ Secure Enclave                               | ✓ TPM (Platform Crypto Provider), VBS enclave                   | ✓ TPM (trusted keys, tpm2, systemd-creds)                   |
| Hardware binds the key to an app     | ✓ Secure Enclave key in the app's access group | ✓ VBS enclave sealing; Windows Hello keys are per application   | No                                                          |
| Trusted user-presence input          | ✓ Touch ID, login password                     | ✓ Windows Hello                                                 | Only a hardware-token touch (X11 has no trusted input path) |

## 4. What this means for the Vault and session history

### 4.1 Where Agent Harbor stands today

| Secret                                                | Where its key lives today                                                                                                                                                                                                | App-bound?                                                                                            |
| ----------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------- |
| History master key (chat and session history, `.ahr`) | `keyring_core`: macOS login Keychain, Windows Credential Manager, Linux Secret Service; a `0600` file on Linux without a Secret Service ([Key storage](../../specs/Encrypted-Chat-History-Database.md#key-storage))      | macOS: yes (trusted-application ACL, partition). Windows, Linux: **no** (model A)                     |
| Vault User Master Key (UMK)                           | Wrapped once per enrolled unlock method: Argon2id passphrase + Secret Key, a random RUK in the OS key store, a RUK sealed to TPM 2.0 PCRs, or a passkey PRF (`crates/ah-vault/src/unlock.rs`)                            | Only as app-bound as the method: the OS store as above; the TPM seal binds to boot state, not to `ah` |
| Proxy CA private keys                                 | The OS store under the same policy; a systemd encrypted credential on a headless Linux proxy host ([Remote LLM Proxy Trust § CA trust and key custody](../../specs/Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody)) | macOS: yes. Linux system unit: bound to a uid, not to the binary                                      |

So on **macOS** Agent Harbor already has what Chrome does not: model B with
caller integrity, provided the binaries are signed with the hardened runtime
and library validation, and no `get-task-allow`
([Credential Threat Model § 3, control 2](../../specs/Credential-Threat-Model.md#3-controls-the-product-provides-or-must-provide)).
Its weak points are the ad-hoc-signed Nix builds, whose designated requirement
is their cdhash, so every update prompts again and trains the user to approve
([Keystore prompts and updates](../../specs/Encrypted-Chat-History-Database.md#keystore-prompts-and-updates)),
and the confused deputy, which no key store addresses.

On **Windows** the history key in Credential Manager is protected exactly as
Chrome's `v10` key was: any same-user process reads it with one API call. On
**Linux** the Secret Service is the same, measured by SDS13
([Sensitive Store Key Custody § Local custody](../../specs/Sensitive-Store-Key-Custody.md#local-custody-per-os-app-binding)).
Both are the "does not stop" rows of that spec's comparison table.

### 4.2 Options

Each option is listed with the threat classes of § 2.4 it changes. "Stops"
means the attack fails or needs a visible user action; "noisier" means it
still succeeds but needs a technique endpoint security products watch for
(injection, elevation); "no" means it is unaffected.

| #       | Option                                                                                                                                                                                                                                                                                                                   | U1 smash-and-grab                  | U2 targeted same-user                                                                                         | A admin/root                                                              | P1 powered off                         | Cost                                                                                                                               |
| ------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------- | ------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- | -------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| **O1**  | Status quo: `keyring_core` stores                                                                                                                                                                                                                                                                                        | macOS stops; Windows, Linux **no** | macOS: prompt; Windows, Linux: no                                                                             | No                                                                        | Stops with disk encryption             | None                                                                                                                               |
| **O2**  | **Chrome-equivalent broker on Windows**: a service under its own account wraps the key with its own DPAPI (or a CNG machine key), checks the caller by Authenticode signature and an admin-owned install path, and **returns the key**                                                                                   | Stops                              | Noisier: inject into `ah.exe`, then keep the key                                                              | No                                                                        | As O1                                  | A Windows service in the MSI (admin install), ~1–2k lines; per-user installs not covered                                           |
| **O3**  | **Key-custody service that never releases the key** (Tier 1 of [Sensitive Store Key Custody](../../specs/Sensitive-Store-Key-Custody.md#tier-1-no-kernel-code)): Windows service, Linux separate-uid broker (SDS13 proof of concept), macOS signed daemon with Keychain items; answers bounded queries with read budgets | Stops                              | Noisier, and **bounded**: injection into a client yields only what that client may read, at the budget's rate | No                                                                        | As O1, plus TPM sealing for the broker | Largest software item: a service per OS, IPC protocol, budgets (already specified). Needs an elevated install on Windows and Linux |
| **O4**  | **Client hardening** of the trusted binaries: macOS hardened runtime and library validation on every build that holds keys; Windows `ProcessSignaturePolicy` (Microsoft- or same-signer DLLs only), Electron fuses; Linux Yama `ptrace_scope` ≥ 1 checked by `ah health`                                                 | —                                  | Raises the cost of injection into the client; does not stop it on Windows or Linux                            | No                                                                        | —                                      | Small; partly done (fuses, macOS signing)                                                                                          |
| **O5**  | **Developer ID signing for every macOS build that holds keys** (team-based designated requirement), so updates keep access without a prompt and users are not trained to approve                                                                                                                                         | —                                  | Removes prompt fatigue (T4b-3)                                                                                | No                                                                        | —                                      | Signing in the Nix build path (in progress for the fleet's `ah`)                                                                   |
| **O6**  | **Hardware-bound unlock with user presence** (passkey PRF, YubiKey, Windows Hello, Touch ID via Secure Enclave key with `userPresence`) for the Vault and for unlocking locked history                                                                                                                                   | Stops                              | Stops silent unlock; a running unlocked session is still exposed                                              | Partly: needs the user's touch, but reads memory once unlocked            | Stops                                  | Vault passkey path exists (M9); history needs the lockable key (SDS4)                                                              |
| **O7**  | **Lockable history and write-only ingest** (SDS4): history key wrapped by a passphrase or O6 key, held only while unlocked; writers hold only a public key                                                                                                                                                               | Stops while locked                 | Stops while locked; exposure limited to unlocked periods                                                      | Same, while locked                                                        | Stops                                  | Specified (☐ SDS4); moderate                                                                                                       |
| **O8**  | **TPM-sealed key bound to the broker** (Linux, Windows): the broker's key sealed to the TPM with a PCR policy, so a disk copy is useless and only the broker's account can reach it                                                                                                                                      | —                                  | —                                                                                                             | No (root can unseal)                                                      | **Stops** even without disk encryption | Small on Linux via systemd credentials; the vault already has a PCR-bound `tpm` backend                                            |
| **O9**  | **VBS enclave on Windows**: the key and the code that uses it run in a signed enclave (VTL1); the host process sees only results                                                                                                                                                                                         | Stops                              | Stops key theft; results returned to the host are still exposed                                               | **Stops key theft by a non-kernel admin**; a VTL0 kernel cannot read VTL1 | Stops (with sealing)                   | Windows 11 24H2-class with VBS on; enclave image signing; C/C++ enclave code; large and new                                        |
| **O10** | **Remote holder** (paired phone or old laptop, later a confidential VM) with a device-bound request key and a per-request display                                                                                                                                                                                        | Stops                              | Stops bulk reads; each read is visible on the second device                                                   | Stops bulk reads                                                          | Stops                                  | A holder app; the largest option; specified as research                                                                            |

### 4.3 What actually raises the bar, per OS

- **macOS.** Keep model B and remove its weak points: O5 (team-signed builds,
  so no repeated prompts), O4 (no build without hardened runtime holds keys),
  and a Secure Enclave key with user presence where a read should need the
  user (O6, O7). The data-protection keychain needs a provisioning profile and
  adds little over the file keychain's access list for a Developer ID app.
- **Windows.** There is no model B for ordinary applications, so the choice
  is between O2 (what Chrome does), O3 (better than Chrome, because the key is
  never released) and, later, O9. O2 alone buys what ABE buys: it moves the
  attack from "read a file" to "inject into `ah.exe`" and leaves an attacker
  who has injected once with the key forever. O3 bounds what an injected
  attacker obtains. O9 is the only design that survives an administrator, and
  only for the key itself.
- **Linux.** The SDS13 broker is model C done better than Chrome (pidfd and
  `SCM_PIDFD` peer identification, a root-owned `/nix/store` path, untraced,
  Yama) and should be the default store once it can run as a separate uid;
  add O8 for the disk. Root defeats it, as root defeats everything on Linux
  short of a TPM with a policy the attacker cannot satisfy.
- **Every OS.** Against the confused deputy and UI driving only the
  application-level controls help: grants, read budgets, step-up on a trusted
  input surface, audit
  ([Sensitive Data Sources § Step-up](../../specs/Sensitive-Data-Sources.md#step-up)).
  Against an administrator only hardware-held keys (O6, O8 with a PCR policy,
  O9) and remote holders (O10) help, and they protect the key, not the data
  already decrypted in a running process.

### 4.4 Recommendation

1. **Do not copy ABE's "return the key to a path-checked caller" design.**
   It is a reasonable choice for a browser that must decrypt thousands of
   cookies per second inside its own process; Agent Harbor's readers make few,
   coarse requests, so it can afford a broker that never releases the key.
2. **Adopt O3 as the cross-platform shape**, starting where the gap is
   largest: Windows (a service under its own account, Authenticode caller
   check through the named-pipe client process id) and Linux (the SDS13 broker
   moved to its own uid, with O8). macOS keeps the Keychain behind its
   existing signed daemon.
3. **Ship O7 (lockable history) with O6 as its unlock**, because it is the
   only option that protects history against every same-user attacker while
   locked, on every OS, without new OS facilities.
4. **Do O4 and O5 now**: they are small and remove the cheapest routes around
   the bindings Agent Harbor already has.
5. **Defer O9 and O10**: both are strong and large; revisit O9 when Windows
   support targets 24H2-class hardware.
6. **Say plainly in `ah doctor` what each platform achieves** (KC-AREQ1): on
   Windows and Linux without O3, a same-user process can read the history
   key.

### 4.5 Consequence for the Windows `v20` question

This research confirms the position taken in the browser-assisted export
question (Q1–Q5): ABE is designed so that the only routes to `v20` cookies
outside the browser are administrator rights or injection into `chrome.exe`,
which are exactly the techniques ruled out (option C). The sanctioned route
remains an extension inside the browser, and Device Bound Session Credentials
put Google sessions out of reach of every export route.

## Verification notes

Sources are cited inline. Facts were checked on 2026-11-23 against the
Chromium source (`main`), Google's and Microsoft's documentation, Apple's
developer documentation and platform security guide, kernel and systemd
documentation, and the research write-ups linked above. Nothing was run on
Windows or macOS for this note. Not verified, and marked where used:

- the exact construction of the post-133 key layers (flag byte, algorithms,
  the CNG key's name) and the `IElevator2` interface;
- how the elevation service obtains the COM client's process id;
- the line that disables ABE for per-user installs (inferred from the
  provider's `kNotSystemLevel` branch);
- the body of the `ApplicationBoundEncryptionEnabled` policy page;
- memory-scraping tools (ChromeKatz) and the timeline of infostealer
  adoption, known from press coverage only;
- that CVE-2019-8526 is the KeySteal fix;
- the VBS enclave attestation API, and how Windows Hello identifies an
  unpackaged desktop application;
- whether DPAPI called inside an AppContainer is scoped to the package.
