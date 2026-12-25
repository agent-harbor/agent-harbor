<!-- cspell:words DPAPI MSIX AppContainer VBS pidfd PEERCRED ptrace Yama SEV SNP TDX HPKE PIV YubiKey yubikeys PRF StrongBox attestor Tinfoil execve memfd untraced Authenticode -->

# Sensitive Store Key Custody

> **Status:** ☐ Proposed (2026-10-20), research-heavy. Requirements are
> `[status:proposed]`. Applies to every sensitive store: the history database
> ([Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md)),
> `.ahr` recordings, and the screen activity archive
> ([Screen-Activity-Archive.md](Screen-Activity-Archive.md)).

## Overview

Every sensitive store is encrypted at rest. The open question is who may
obtain the key that reads it. Today the answer is "the OS store, which on
macOS releases it only to the signed Agent Harbor binaries". That is a strong
answer on macOS because the OS attests the requester's code identity. This
spec asks how far that model ports to Windows and Linux, and which other
custodians (hardware tokens, a second device, a confidential VM) could hold
the key, and how each of them would know that the requester is Agent Harbor.

The threat this serves is SDS-AREQ1 in
[Sensitive-Data-Sources.md](Sensitive-Data-Sources.md): same-user malware
(T4 in [Credential-Threat-Model.md](Credential-Threat-Model.md)) that treats
the store as loot. A second threat is new here: **compelled access to a
hosted store**, where the vendor is asked, legally or otherwise, to hand over
a user's data.

The private keys of the LLM proxy's CAs are held by the same local custody
([RLP-AREQ3](Remote-LLM-Proxy.md#rlp-areq3-no-other-application-can-obtain-a-proxy-ca-private-key),
[Remote-LLM-Proxy-Trust.md § CA trust and key custody](Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody)):
a signing key, not a store's read key, but its loss is as serious, because a
trusted CA key lets its holder intercept the user's traffic. The per-OS
limits below apply to it unchanged.

## Authoritative Requirements

`[status:proposed]`.

### KC-AREQ1: Same-user malware cannot obtain a read key silently

On every supported platform, a process running as the user that is not an
Agent Harbor binary cannot obtain a store's read key without a prompt or
confirmation the user can see. Where a platform cannot meet this, the product
says so in `ah doctor` and in the setup flow. Observed: a test binary running
as the user fails to read the key, or triggers a visible prompt, on each
platform that claims support.

### KC-AREQ2: Writing never needs the read key

Every writer of a sensitive store (history ingest, the recorder, the screen
capture tool) holds only a public key. Observed: a writer process has no
access to any private key, and a compromise of it reveals nothing already
written.

### KC-AREQ3: A hosted store gives the vendor nothing to hand over

When a store, or the key that reads it, is held by an Agent Harbor-operated
service, the operator of that service cannot read the content, and the user
can verify that claim. Observed: the hosted holder releases the key only to a
client that verifies the holder's attestation against measurements the user
can rebuild or audit, and a holder running an unannounced image fails that
verification.

## The core problem: authenticating the requesting app

Encryption at rest moves the question to "who gets the key". Three kinds of
answer exist:

1. **The OS vouches for the caller's code identity.** The OS knows which
   binary is calling and can check its signature. The macOS Keychain and
   Android's Keystore do this. It is the strongest model available on
   ordinary hardware, and it is local only.
2. **A device-bound key stands in for the app.** A non-exportable key
   (Secure Enclave, TPM, StrongBox) is created on the client, and the local OS
   lets only the Agent Harbor app use it. A remote holder pins that key's
   public half at pairing and serves only requests signed with it. The remote
   holder does not verify the app; it verifies the key, and the local OS
   guarantees only the app can use the key. This is how app identity crosses a
   network without a TEE on the client.
3. **Hardware attestation of the code.** App Attest (Apple), Android key
   attestation, or a TEE quote (SEV-SNP, TDX) proves to a remote party what
   code holds a key. This is the only model where the remote party learns
   the code identity directly, and it needs specific hardware or OS support.

Answer 2 is the "clever way" for network custodians: it reduces the remote
problem to the local one. Its strength is exactly the strength of the local
OS's app binding (answer 1) on the client platform, plus a one-time pairing
ceremony the user confirms.

## Local custody: per-OS app binding

| Platform | OS store                                                | Binds an item to an app?                                                                                                                                                                                                                                                                                    | What gives app binding                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| -------- | ------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| macOS    | Keychain (+ Secure Enclave for keys)                    | **Yes.** Items carry a trusted-application ACL or a keychain access group tied to the signing team and entitlements; another binary gets a visible prompt ([Apple: keychain access groups](https://developer.apple.com/documentation/security/sharing-access-to-keychain-items-among-a-collection-of-apps)) | Already the design: signed, hardened-runtime builds; the daemon also checks a peer's code signature from its audit token ([Sensitive-Data-Sources.md § Daemon authentication](Sensitive-Data-Sources.md#daemon-authentication)). Secure Enclave keys are non-exportable ([Apple](https://developer.apple.com/documentation/security/protecting-keys-with-the-secure-enclave)).                                                                                                                                                                                                                                                                                                                    |
| Windows  | DPAPI, Credential Manager                               | **No.** DPAPI protects data to the user's logon credentials: any process of the same user can decrypt it ([CryptProtectData](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata)). Optional entropy is just another secret to store.                                       | Options, none free: (a) **VBS enclaves**: a signed enclave inside the app's address space holds the key and releases data only after its own checks; needs Windows 11 24H2-class builds with VBS/HVCI and a Trusted Signing certificate ([VBS enclaves](https://learn.microsoft.com/windows/win32/trusted-execution/vbs-enclaves)). This is how Recall protects its store. (b) **A separate-account broker service**: the key lives in a service running as another account; it checks the caller's process image signature (Authenticode) before serving. (c) **Packaged app identity** (MSIX/AppContainer): storage isolated per package; to be verified for the daemon and CLI shapes we ship. |
| Linux    | Secret Service (GNOME Keyring, KWallet), kernel keyring | **No.** Any client on the user's session bus can request any item once the collection is unlocked ([Secret Service API](https://specifications.freedesktop.org/secret-service-spec/latest/)).                                                                                                               | (a) **A broker running as a separate uid** (a system service) holds the key, accepts requests on a Unix socket, identifies the peer with `SO_PEERCRED` / a pidfd, and serves only when the peer's executable is a root-owned, immutable path (a `/nix/store` path of a known Agent Harbor build) and `ptrace` of it is restricted (Yama `ptrace_scope` ≥ 1, [Yama](https://www.kernel.org/doc/html/latest/admin-guide/LSM/Yama.html)). Same-user malware can then still drive the real binary (confused deputy) but cannot read the key. (b) TPM-sealed key with the broker as the only unsealer. (c) Without either, Linux meets KC-AREQ1 only through step-up (a passphrase per unlock).        |

On macOS the app binding is only as stable as the binary's designated
requirement. A Developer ID build's names its team, so updates keep their
access. An ad-hoc-signed build (a Nix build) has its cdhash as its
requirement, so every update is a new application to the Keychain and is
asked again. How Agent Harbor bounds that prompt, and why it keeps the
binding rather than trusting any application, is in
[Encrypted-Chat-History-Database.md § Keystore prompts and updates](Encrypted-Chat-History-Database.md#keystore-prompts-and-updates).

**Linux broker proof of concept (SDS13, measured 2026-10-29).** Option (a)
was built and measured on Linux (`ah-key-custody`; kernel 6.18.55, Yama
`ptrace_scope` = 1). The broker identifies the sender of every message by the
kernel-attached `SCM_CREDENTIALS` and `SCM_PIDFD` (stronger than `SO_PEERCRED`,
which names only the process that called `connect`, so an inherited or passed
socket, or an `execve` after connecting, would be judged wrongly), snapshots
the peer through its pidfd-bound `/proc/<pid>`, and serves only a pinned,
root-owned, immutable `/nix/store` executable that is untraced, under Yama
`ptrace_scope` ≥ 1, and maps no code from outside the store. Measured: the
pinned build obtained the key's MAC; a byte-identical copy run from a
user-writable path was refused (`not-pinned`); and a `ptrace`-attached
instance of the pinned build was refused (`traced`). The comparison against
the Secret Service confirmed the leak it cannot prevent: an unlocked item was
read by an arbitrary same-user process on the session bus with no prompt. The
macOS and Windows experiments remain outstanding (they require those
platforms).

What none of these stop: malware that drives the real Agent Harbor binary or
UI (the confused deputy, T4b-1). That is why reads are also gated by the
daemon's grants, read budgets, step-up and audit
([Sensitive-Data-Sources.md § Step-up](Sensitive-Data-Sources.md#step-up)).

## Protection tiers

App binding of the key store is only the first obstacle. A same-user attacker
has cheaper routes that go around it, by taking over a process that is
allowed to use the key. The tiers below name the controls that close those
routes, and what each tier needs from the platform.

### Same-user threats the tiers answer

| Threat                                       | Example                                                                                                               |
| -------------------------------------------- | --------------------------------------------------------------------------------------------------------------------- |
| Process memory access and code injection     | `ptrace`, `/proc/<pid>/mem`, `LD_PRELOAD` and `DYLD_INSERT_LIBRARIES`, Windows DLL injection and `WriteProcessMemory` |
| Turning a signed runtime into an interpreter | `ELECTRON_RUN_AS_NODE=1`, `--inspect` and the Node inspector, Chromium remote debugging                               |
| Tampering with files the signed binary loads | User-writable config, plugins, scripts, an unpacked `app.asar`, extensions                                            |
| Driving the UI                               | Accessibility APIs and synthetic input that click "reveal" or "export" in the real app                                |
| Capturing the user's password                | A `sudo` alias or a fake prompt in the user's shell captures the password the next time the user types it             |

The last row means that "the user has no passwordless sudo" is **not** a hard
boundary against same-user malware: it can wait for the user to type the
password into a shell it controls. Controls that rely on root being out of
reach for the attacker must assume that this can fail.

### Tier 1: no kernel code

Tier 1 works everywhere Agent Harbor runs, without kernel components:

- **A per-OS key-custody service under a separate identity.** On Linux, a
  system service running as its own uid. On Windows, a Windows service under
  its own account. On macOS, the signed daemon with its keys in the Keychain
  bound to it (and Secure Enclave keys where possible). The service **never
  releases a key**. It answers queries (search, fetch) with results that are
  masked and charged to the caller's read budget
  ([Sensitive-Data-Sources.md § Read budgets](Sensitive-Data-Sources.md#read-budgets)).
- **Peer verification by signed binary**, on every connection. The service
  accepts only the specific executables it names as custody clients: a valid
  Agent Harbor signature, or membership in a known Agent Harbor build, is
  necessary but never sufficient. A Node.js-bearing runtime of the same signer
  and build — `ah-node`
  ([Agent-Harbor-Electron.md § The ah-node gate](Agent-Harbor-Electron.md#the-ah-node-gate)) —
  is therefore never accepted as a peer:
  - macOS: the peer's audit token, then its code signature (team id and
    designated requirement). The designated requirement pins the identifier,
    so `ah-node` — the app's team but a different identifier — does not match.
  - Windows: the named-pipe client process id
    (`GetNamedPipeClientProcessId`), then that image's Authenticode signature,
    for packaged builds its MSIX package identity, and its signed
    `OriginalFilename`, which must be one of the named custody-client
    executables and never `ah-node.exe`.
  - Linux: `SO_PEERCRED` and a pidfd for the peer (so the pid cannot be
    recycled during the check), and its executable must be a root-owned file
    under `/nix/store` that belongs to a known Agent Harbor build and whose
    name is one of the named custody-client executables, never `ah-node`.
- **Step-up only on trusted input surfaces**, where another same-user process
  cannot type or click for the user:
  - macOS: Touch ID or the login password through `LocalAuthentication`.
  - Windows: Windows Hello, which runs on the secure desktop.
  - A hardware-token touch, on any platform.
  - Linux has no equivalent on X11, where any client can read and inject
    input. Wayland with a polkit agent is better but weaker than the above.
    On Linux, step-up therefore leans on a hardware-token touch where one is
    enrolled, and otherwise counts as weaker evidence (smaller budget
    increments).
- **Client hardening**, so the signed binaries the service trusts cannot be
  turned into tools:
  - macOS: hardened runtime, library validation, no `get-task-allow`
    entitlement on release builds.
  - Electron (all platforms): fuses with `RunAsNode` and the Node inspector
    off, and asar integrity validation on.
  - Windows: a process mitigation policy that allows only Microsoft-signed or
    same-signer DLLs (`ProcessSignaturePolicy`).
  - No code from user-writable locations is loaded by the trusted binaries;
    configuration is data, never code.

What Tier 1 does not stop on Linux and Windows: a same-user attacker can still
`ptrace` a client process (subject to Yama on Linux) or inject into it on
Windows. It cannot attach to the service, which runs under another identity.
So it can steal what a client has already received, but it cannot read the
keys or bypass the budget.

### Tier 2: kernel-side enforcement

Tier 2 is **installed by the Agent Harbor installer itself**. The installer
already runs elevated, because it installs the privileged components the
product needs (for example the per-worktree AgentHarborFS snapshot daemons).
Tier 2 is part of a normal install, not an optional add-on for administrators.

| Platform | Mechanism                                                                                                                                                                                                                                                                                                                                                                                          | Prerequisites and risks                                                                                                                                                                                                                                                                                |
| -------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Linux    | A BPF LSM policy: deny `ptrace` and `/proc/<pid>/mem` access to Agent Harbor processes from anything but root; allow only allowlisted `/nix/store` executables (by inode and content hash) to open archive and history files and to connect to the service socket; refuse to `exec` an Agent Harbor binary with `LD_PRELOAD` or similar in its environment. IMA or fs-verity for binary integrity. | Needs `lsm=bpf` in the kernel command line (a NixOS kernel parameter the installer sets; a reboot). AppArmor or SELinux profiles are the fallback where BPF LSM is unavailable.                                                                                                                        |
| macOS    | An Endpoint Security system extension: `AUTH` events on open of Agent Harbor data files and on `get-task` for Agent Harbor processes, allowed only for Agent Harbor's signed binaries.                                                                                                                                                                                                             | The Endpoint Security entitlement is granted by Apple on request. The user approves the system extension once. **External dependency.**                                                                                                                                                                |
| Windows  | A file-system minifilter guarding the data files, and `ObRegisterCallbacks` that strip VM-write and other dangerous handle rights from handles opened to Agent Harbor processes.                                                                                                                                                                                                                   | An EV code-signing certificate and Microsoft attestation signing for the driver (**external dependencies**). A kernel bug can crash the machine, so the driver ships with a kill switch. Protected Process Light is not available to vendors outside the anti-malware program, so it is not an option. |

**Visible degradation.** The daemon reports the active protection level
(Tier 1, Tier 2, and which components are active or failed) in `ah health`
and in the GUI. With Tier 2 absent or failed, read budgets shrink and step-up
thresholds tighten automatically, so a weaker machine leaks less per unit of
time instead of failing silently.

### What no tier stops

- **Root or administrator.** An attacker with root or admin rights defeats
  every tier: it can unload the BPF policy, the system extension or the
  driver, and read any process. Only hardware isolation (a TEE, the Secure
  Enclave, a TPM-bound key, a remote holder) helps there, and only for the
  keys those hold.
- **The confused deputy.** Malware, or a prompt injection, that steers a
  legitimately granted agent session gets what that session may read. This is
  covered by the session's grant, its read budget, audit, and egress controls
  ([Outbound-Secret-Shielding.md](Outbound-Secret-Shielding.md)), not by key
  custody.
- **The screen.** Whatever the UI displays can be captured; see the
  display-is-disclosure assumption in
  [Sensitive-Data-Sources.md](Sensitive-Data-Sources.md).

## Remote custodians

### A second device (old phone, old laptop) as key holder

The holder keeps the archive's private key (or the archive itself) and
serves decrypt or search requests over the network.

- **Authenticating the requester:** at pairing, the client creates a
  device-bound key that only Agent Harbor can use (Secure Enclave on macOS,
  TPM or a VBS-enclave key on Windows, the broker's TPM key on Linux). The user
  confirms the pairing on both screens by comparing a short code. The holder
  pins the client's public key and serves only signed requests.
- **Trusted display:** a phone can show each request ("search screen archive
  for 'invoice', 14:02, from laptop") and require a tap. That gives the
  user a confirmation channel malware on the laptop cannot fake. It is the
  strongest consent signal in this spec.
- **What it defends:** a stolen laptop disk, malware on the laptop that tries
  bulk reads without the user (every read is visible on the phone or budgeted
  by the holder). **What it does not:** malware that waits for the user to
  approve a legitimate request and reads the response in the laptop's memory.

Android's key attestation records the attesting app's package and signing
certificate in the certificate extension (`attestationApplicationId`,
[AOSP key attestation](https://source.android.com/docs/security/keystore/attestation)),
so a phone app holder can also prove to the laptop that it is the genuine
Agent Harbor holder app.

### Hardware tokens (YubiKey, smart cards)

- **Role:** user presence and unwrap. A token can hold or derive the key that
  unwraps an archive's private key (FIDO2 `hmac-secret`/PRF, PIV decryption,
  OpenPGP card), so reading requires the token and a touch.
- **Not app identity:** the token answers any local process that can reach it
  and presents the PIN. It proves a human was present, not which program
  asked.
- **Fit:** good for the read path of a personal archive (search sessions start
  with a touch), poor for continuous use. The write path needs no token
  because writers hold only public keys (KC-AREQ2). The vault already plans
  these adapters
  ([Credential-Threat-Model.md § 3, item 4](Credential-Threat-Model.md#3-controls-the-product-provides-or-must-provide)).

### Split keys

The read key is split, for example with HKDF over two shares or 2-of-2
secret sharing: one share in the local OS store (app-bound), one on a remote
holder (phone, hosted holder). Neither side alone can read. A stolen laptop,
or a compromised holder, gets nothing. Combined with the device-bound request
key above, a holder releases its share only to the paired Agent Harbor client.

### An AgentHarborOS confidential VM as holder

For users who want hosted storage without trusting the vendor (KC-AREQ3):

- The holder is an AgentHarborOS image (a ReproOS configuration) running in a
  confidential VM (AMD SEV-SNP or Intel TDX). Its memory is encrypted against
  the host, and its disk is sealed to its measured state
  (`reprobuild-pm` repo, `spec/ReproOS-Remote-Attestation.md` § 9, a private
  repo, so it is cited by path rather than linked).
- Before sending a key or a key share, the client verifies the holder's
  attestation report against expected measurements. The image is
  byte-reproducible, so the user (or independent rebuilders) can rebuild it
  and get the same measurement (verification postures in § 7.3 of the same
  spec).
- **Transparency:** every measurement the client will accept is published in
  an append-only log before any holder runs it. The client refuses a
  measurement that is not in the log. A legal order to deploy a backdoored
  image therefore cannot be served silently: it would have to be published,
  where users and rebuilders see it.
- **What it defends:** the vendor's operators, the cloud host and a subpoena
  served on the vendor cannot read stored data. **What it does not:** a
  hardware vulnerability in the TEE itself, or a client that skips
  verification. The client is open and pinned to make the second unlikely.
- Requester identity: the holder authenticates the client by its paired
  device key, as for a phone holder. Optionally the client attests too, where
  the platform supports it.
- **Other uses of the same holder.** The hosted login mailbox runs in such an
  instance: it receives a provider's sign-in mail itself and seals each message
  to the mailbox owner's public key
  ([Communication-Channels.md § Email Channel](Communication-Channels.md#email-channel)).

### Client attestation, where available

- **Apple App Attest** proves to a server that a request comes from a genuine
  instance of an app. On macOS it is limited: Apple forum answers state that it
  works only in the main app bundle in a user context, not in daemons or
  extensions, and developers report `isSupported` returning false
  ([Apple developer forums](https://developer.apple.com/forums/thread/836329)).
  Treat it as an optional extra for the GUI app, not a foundation.
- **Android key attestation:** strong, as above.
- **Windows:** TPM key attestation proves a key is TPM-resident, not which
  app uses it. App identity on the client remains local (VBS enclave or broker).

## Comparison against SDS-AREQ1

| Model                              | Same-user malware reading files | Same-user malware asking for the key | Confused deputy (driving AH) | Stolen device              | Vendor / subpoena     |
| ---------------------------------- | ------------------------------- | ------------------------------------ | ---------------------------- | -------------------------- | --------------------- |
| macOS Keychain (app-bound)         | Stops                           | Visible prompt                       | Budgets, step-up, audit only | Stops (with FileVault)     | n/a (local)           |
| Windows DPAPI as is                | Stops raw-file grabs only       | **Does not stop**                    | Same                         | Stops (with BitLocker)     | n/a                   |
| Windows VBS enclave or broker      | Stops                           | Stops                                | Same                         | Stops                      | n/a                   |
| Linux Secret Service as is         | Stops raw-file grabs only       | **Does not stop**                    | Same                         | Depends on disk encryption | n/a                   |
| Linux separate-uid broker          | Stops                           | Stops (absent root or ptrace)        | Same                         | Stops with TPM sealing     | n/a                   |
| Phone holder + trusted display     | Stops                           | Stops                                | **Visible per request**      | Stops                      | n/a                   |
| Hardware token for reads           | Stops                           | Needs a touch                        | Needs a touch                | Stops                      | n/a                   |
| Confidential-VM holder + split key | Stops                           | Stops                                | Budgets, step-up, audit      | Stops                      | **Stops**, verifiably |
| Tier 1 custody service (any OS)    | Stops                           | Stops (keys never leave the service) | Budgets, step-up, audit      | As the OS store            | n/a                   |
| Tier 1 + Tier 2 kernel policy      | Stops                           | Stops, and client memory is guarded  | Budgets, step-up, audit      | As the OS store            | n/a                   |

The "Linux Secret Service as is" and "Linux separate-uid broker" rows were
confirmed on Linux by the SDS13 proof of concept (2026-10-29): the Secret
Service served an unlocked item to an arbitrary same-user process silently,
and the broker served only the pinned `/nix/store` build, refusing a
user-writable copy and a `ptrace`-attached instance — i.e. it stops a same-user
process asking for the key, absent root or an already-permitted `ptrace`. The
macOS and Windows rows are not yet measured.

## Open Questions

- **Windows choice.** VBS enclaves (strong, new, hardware- and build-gated)
  versus a separate-account broker service (works everywhere, weaker against
  admin malware). Possibly both, with the broker as the fallback.
- **Linux broker and root.** The broker needs a system service and an
  installer step that runs as root. That fits Nix and package installs, not
  user-local installs. _SDS13 (2026-10-29): the mechanism was proven without
  root by running the broker as the same uid as its clients; the full peer
  check (per-message `SCM_CREDENTIALS`/`SCM_PIDFD`, the pinned-`/nix/store`
  path check, Yama `ptrace_scope`, trace and mapping checks) is exercised there.
  `Broker::bind` refuses to start a cross-uid broker that lacks `CAP_SYS_PTRACE`.
  The separate-uid install and the TPM-sealed-key variant still need an
  operator/root step and are outstanding._
- **MSIX/AppContainer.** Whether packaged-app isolation covers a daemon and a
  CLI as we ship them needs a proof of concept.
- **Phone holder app.** A new mobile app is a large surface. Is a laptop-only
  pairing (old laptop as holder) enough for a first version?
- **Transparency log.** Reuse the reprobuild evidence log, or a separate log
  for AgentHarborOS measurements?
- **Tier 2 on non-NixOS Linux.** Distributions without BPF LSM enabled need
  the AppArmor or SELinux fallback, or the kernel parameter plus a reboot. Which
  distributions are supported at Tier 2?
- **Tier 2 signing lead times.** The Endpoint Security entitlement and the
  Windows driver attestation signing are granted by third parties. Until they
  are, those platforms ship at Tier 1 with the tightened budgets.
- **Budget tightening factors.** How much smaller budgets and step-up
  thresholds are at Tier 1 than at Tier 2 needs data from real use.
