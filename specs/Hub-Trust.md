---
status: Draft
last_updated: 2026-11-09
---

<!-- cspell:words MRTD RTMR RTMRs -->

# Hub Trust

> **Status:** ☐ Proposed, 2026-11-09. Nothing here is implemented. The
> requirements are the operator's (2026-11-09). Its first user is the
> attestation of managed TEE executors
> ([Fleet-Balance/Compute-Remedies.md → Attestation](Fleet-Balance/Compute-Remedies.md#attestation)).
>
> **Amendment:** ☐ Proposed, 2026-12-10, awaiting the owner's approval:
> [Key binding](#key-binding). The endorsed key is generated inside the
> attested boot, and the endorsement checks that binding. Before it, the
> endorsement named "the executor's enrollment public key", which the hub
> generates at enrollment today, and nothing tied that key to the boot the
> report attests (security finding of 2026-12-10,
> `issues/2026-12-10-hub-trust-endorses-an-enrollment-key-the-untrusted-hub-generates-and-nothing-binds-it-to-the-attested-boot.org`).

## Summary

A user's daemon connects to one or more hubs (`[servers.<name>]`,
[Auto-Daemonization.md](Auto-Daemonization.md)). Each hub has a **trust level**.
A **trusted** hub, typically one the user or their organization runs itself, may
judge executors on its own. An **untrusted** hub, such as the commercial Agent
Harbor hub, may not. For an untrusted hub, the user's own daemon verifies an
executor's attestation and signs an **executor endorsement**: a statement that
authorizes the hub to carry out named actions with that one executor. Whoever
releases a secret to an executor checks the endorsement, so a hub that misroutes
work gains nothing.

This extends the model the credential vault already follows. The platform is a
blind relay, and security-authoritative bindings are signed by user devices and
checked by clients, never taken from a server's assertion
([Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md)).

## Authoritative Requirements

<!-- provenance: developer -->

Stated by the operator on 2026-11-09.

### HTRUST-AREQ1: Each hub has a configured trust level

When a hub is configured, its trust level is configured with it. Self-hosted hubs
are typically trusted. The commercial Agent Harbor hub is not. Rationale: the
user decides whom they trust with their code, credentials and money. Observed:
`ah config` shows each configured hub's trust level and where it was set.

### HTRUST-AREQ2: For an untrusted hub, the local daemon verifies TEE attestations and authorizes the hub

When a hub is untrusted, the user's local daemon verifies the TEE attestation of
an executor the hub offers, and signs statements that authorize the hub to carry
out actions in relation to that verified executor. Rationale: a rented
confidential executor is only worth its confidentiality if the party renting it
out is not the one vouching for it. Observed: under an untrusted hub, an
executor whose attestation no user device has verified receives no session and
no credential.

## Trust levels

```toml
[servers.home]
url = "https://hub.home.arpa:8443"
trust = "trusted"

[servers.agent-harbor]
url = "https://app.agent-harbor.com"
trust = "untrusted"
```

| Level       | The hub may, on its own judgement                                                           | Needs an endorsement from a user device                                        |
| ----------- | ------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------ |
| `trusted`   | Verify executor attestations, admit executors, place sessions, ask for credentials for them | Nothing                                                                        |
| `untrusted` | Store and relay, order work, report state                                                   | Every action of the [endorsement grants](#executor-endorsement) on an executor |

- **Defaults.** A hub added with `ah login --server` for a self-hosted server is
  `trusted`. The commercial Agent Harbor hub, recognized by its platform
  identity, is `untrusted`, and cannot be raised: the confidentiality of managed
  executors is meant to hold without trusting the platform that rents them.
- **Security-critical key.** `servers.<name>.trust` is resolved by the monotonic
  policy floor
  ([Configuration.md → Security-critical keys](Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)).
  It is read from the user scope and the org scope. A lower-trust scope can only
  lower it, and an org admin can pin a hub `untrusted` for every member.
- **Owned executors** that enrolled through the user's own login
  ([Executor-Enrollment.md §2.4](Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine))
  hold a device key in the user's signed membership chain. They endorse
  themselves, so an untrusted hub can still use the user's own machines.

## Executor endorsement

```text
ExecutorEndorsement
  version        1
  hub            the hub's identity (its TLS public key fingerprint and URL)
  executor_id    the executor's id at that hub
  executor_key   SHA-256 of the executor's attested key (its SubjectPublicKeyInfo), see Key binding
  key_binding    tee-report-data | tpm-certify | none: how the verifier proved that
                 executor_key was generated inside the attested boot (none only under
                 allow-non-tee-managed)
  tee            { vendor: amd-sev-snp | intel-tdx, measurements, image: <name>@<digest>, tcb }
  report_digest  SHA-256 of the attestation report that was verified
  grants         subset of: sessions.place, credentials.relay, workspace.attach, lifecycle.manage
  scope          the org and workspaces it covers
  verified_at    when the report was verified
  expires_at     verified_at + fleet.attestation.endorsement-ttl (default 24h)
  signer         the device id
  signature      by the signer's device key
```

- **Grants.** `sessions.place` lets the hub start sessions there.
  `credentials.relay` lets vault clients and the LLM proxy seal credentials and
  leases to `executor_key`. `workspace.attach` lets daemons push branches and
  workspaces to it. `lifecycle.manage` lets the hub stop and restart it. A
  daemon grants all four unless the user's policy narrows them.
- **Who checks.** Every party that releases something to an executor checks
  that a valid endorsement names the executor's key, the hub it came through and
  a grant for the action. These parties are the vault clients that seal
  credentials, the LLM proxy that issues leases, daemons that push workspaces,
  and the executor itself, which refuses a session the hub sends without a
  matching endorsement. The signer must be a device of the user's signed
  membership chain, checked from that chain and not from the hub. Each of
  them also refuses an endorsement with no `key_binding`, or with
  `key_binding = none` unless the user set `allow-non-tee-managed` for that
  hub, and seals only to the public key whose SHA-256 is `executor_key`, never
  to another key the hub presents with it ([Key binding](#key-binding)).
- **What a misbehaving hub gets.** A session it routes to an unendorsed executor
  starts without credentials or workspace, and every client shows the executor
  as unverified.

## Verification by the daemon

1. The hub asks the user's connected daemons to verify a new or restarted
   executor (a `verify_executor` request on the daemon's upstream connection).
   One daemon claims it. A device marked `fleet.attestation.verifier = true`, for
   example an always-on machine, claims first.
2. The daemon sends its own nonce to the executor (relayed by the hub, which
   cannot alter what the CPU signs) and receives the executor's attested public
   key, a signature over the nonce made with its private half, and a report
   whose report data binds the nonce, the hub and that key, as
   [Key binding](#key-binding) defines.
3. It verifies the report's certificate chain against the CPU vendor's root,
   fetching the vendor collateral (AMD KDS, Intel PCS) directly and not through
   the hub. It checks the report's measurement set (the launch measurement,
   and on Intel TDX the runtime measurement registers as well) against the
   list of managed-executor image measurements, which is signed by the Agent
   Harbor release key that the daemon's build pins.
4. It runs the [binding check](#the-endorsements-binding-check).
5. On success it signs the endorsement and stores it at the hub, where every
   checker can fetch it. On failure it records the reason, and the executor
   stays unverified.
6. The endorsement is renewed before it expires by repeating 2 to 5. It lapses
   when the executor restarts or rotates its key.

When no user device is online, new executors wait in `pending_endorsement`, and
the remedy that rented them says so
([Remedies.md → Lifecycle](Fleet-Balance/Remedies.md#lifecycle)).

Under a **trusted** hub the hub runs the same verification itself, and daemons
skip it unless `fleet.attestation.verify-on-trusted` is set.

## Key binding

> ☐ Proposed, 2026-12-10, awaiting the owner's approval.

Credentials, leases and workspaces are sealed to the key that `executor_key`
names, so whoever holds its private half reads them. Under an untrusted hub that
must be the attested executor alone, never the hub. A valid report does not
prove this by itself. It shows which image booted, and the image's own code
decides which key the report names: code that takes a key from outside makes
the report vouch for an outsider's key. What makes the key safe is where it was
generated, and that the report ties it to the boot it attests.

### Where the key is generated

- **Inside the attested environment.** The managed-executor image generates
  the attested key at boot, inside the TEE (in the guest's encrypted memory) or
  inside a TPM that the attestation covers ([TPM-held keys](#tpm-held-keys)).
  Its private half never leaves that environment: it is not sent to the hub,
  not written where the hub or the host can read it, and never loaded from
  outside.
- **Never from the hub.** A key that existed outside the attested environment
  is never endorsed, even when a valid report names it. That covers a key the
  hub generated (the hub generates the executor's SVID key at enrollment until
  the K3 step of
  [Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains)),
  a key carried in the bootstrap payload
  ([Cloud-VM-Bootstrap-Wire.md](Cloud-VM-Bootstrap-Wire.md)), and a key
  restored from a disk or snapshot the hub can read. The attested key is
  therefore not the SVID key the hub issues, unless the SVID's certificate
  request carries the attested key itself.
- **Generated by measured code.** The program that generates the key and asks
  for the report is part of the measured boot. The list of managed-executor
  image measurements therefore names, for each image, every measurement that
  covers the boot chain up to that program. On AMD SEV-SNP that is the launch
  measurement with measured direct boot (firmware, kernel, initrd and kernel
  command line, which pins the root filesystem's dm-verity hash). On Intel TDX
  it is `MRTD` and `RTMR[0]` to `RTMR[2]`, replayed from the boot event log.
  For a TPM it is the boot PCRs. A measurement of the firmware alone, such as
  TDX `MRTD` without the RTMRs, does not cover the key generator, and the
  verifier refuses it. The image offers no way to load a key, and that measured
  code is what guarantees that the key in its report is one it generated.

### The report binds the key to this boot

The key generator fills the report's 64-byte report data with

```text
SHA-512( "agent-harbor/hub-trust/executor-key/v1" ‖ nonce ‖ hub ‖ SPKI(attested key) )
```

where `nonce` is the verifier's nonce (step 2 of
[Verification by the daemon](#verification-by-the-daemon)), `hub` is the
fingerprint of the hub's TLS public key as the executor itself sees it on its
connection, and `SPKI` is the DER SubjectPublicKeyInfo of the attested public
key. The key is generated anew at every boot, whether TEE memory or a TPM
holds it. A restarted executor therefore presents a new key and needs a new
endorsement. The key of the earlier boot is discarded with that boot (a
TPM-held one is never loaded again), so its endorsement unlocks nothing.

### TPM-held keys

Where a TPM holds the key (the virtual TPM of a confidential VM, or a discrete
TPM on rented hardware), the TPM generates it: `TPM2_Create` with `fixedTPM`,
`fixedParent` and `sensitiveDataOrigin` set, so that the TPM made the key and
cannot export it, under an authorization policy bound to the boot PCRs. An
attestation key certifies it with `TPM2_Certify`, whose `qualifyingData`
carries the verifier's nonce, and a `TPM2_Quote` over the boot PCRs with the
same nonce shows the measured boot. The attestation key is bound to the
hardware in turn: a virtual TPM's by a TEE report whose report data names it, a
discrete TPM's by its endorsement-key certificate chain to the TPM vendor's
root. This is `key_binding = tpm-certify`. The report-data binding above is
`key_binding = tee-report-data`.

A discrete TPM without a TEE proves where the key was generated and which boot
may use it. It does not make the machine's memory confidential, so such an
executor stays under [Executors without a TEE](#executors-without-a-tee).

### The endorsement's binding check

The verifying daemon signs an endorsement only when all of these hold, and it
records the binding it checked in `key_binding`:

1. The report's chain and measurement set pass step 3 of
   [Verification by the daemon](#verification-by-the-daemon).
2. The report data, or for `tpm-certify` the certified key's name and the
   `qualifyingData`, equals what this section prescribes, recomputed by the
   daemon from its own nonce, the hub the request came through and the
   presented public key. A report over another nonce, another hub or another key
   is refused.
3. The executor's signature over the nonce verifies with the presented public
   key, so the executor holds the private half.
4. `executor_key` in the endorsement is the SHA-256 of exactly that public key.

Every checker named under [Executor endorsement](#executor-endorsement) then
refuses an endorsement without `key_binding`, or with `key_binding = none`
where `allow-non-tee-managed` is not set for that hub, and seals only to the key
whose SHA-256 is `executor_key`.

### Threats

| ID        | Threat                                                                                                                                                                                                           | Answer                                                                                                                                            | Acceptance |
| --------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- |
| HTRUST-T1 | The untrusted hub generates the executor's key (as it generates the enrollment key today) or ships one in the bootstrap payload, the genuine image reports it, and the hub unseals everything sealed to that key | The image generates the key inside the attested environment and offers no way to load one. A key that existed outside it is never endorsed        | HTRUST-AC1 |
| HTRUST-T2 | A modified image binds a supplied key, and the verifier checks a measurement that does not cover it (TDX `MRTD` alone, SEV-SNP without measured direct boot)                                                     | The list names the full measurement set up to the key generator. A firmware-only measurement is refused                                           | HTRUST-AC2 |
| HTRUST-T3 | The hub replays an earlier report, or one it obtained through another hub                                                                                                                                        | The report data binds the verifier's nonce and the hub's TLS key as the executor sees it                                                          | HTRUST-AC3 |
| HTRUST-T4 | The hub presents a valid report together with a key of its own, so that checkers seal to that key                                                                                                                | The report data names the key, the executor proves possession over the nonce, and checkers seal only to the key whose hash is `executor_key`      | HTRUST-AC3 |
| HTRUST-T5 | The key outlives the boot it was attested in (persisted to a disk the hub can read, or restored after a restart)                                                                                                 | The private half exists for one boot only, in TEE memory or as a non-exportable TPM key bound to the boot PCRs. A restart needs a new endorsement | HTRUST-AC4 |
| HTRUST-T6 | A checker accepts an endorsement that records no binding                                                                                                                                                         | Every checker refuses a missing `key_binding`, and refuses `none` outside `allow-non-tee-managed`                                                 | HTRUST-AC5 |

### Acceptance criteria

- **HTRUST-AC1.** The managed-executor image's attestation responder, given a
  key in its bootstrap payload or in the enrollment response, reports the key it
  generated and never the one it was given. Against a mock hub that supplies a
  key, a credential sealed to the endorsed `executor_key` cannot be opened with
  the supplied key.
- **HTRUST-AC2.** A scripted Intel TDX report whose `MRTD` matches a list entry
  but whose `RTMR[0]` to `RTMR[2]` do not, and an AMD SEV-SNP report without the
  kernel, initrd and command-line hashes of measured direct boot, are refused.
- **HTRUST-AC3.** A report whose report data was computed over a stale nonce,
  over another hub's fingerprint or over another key, and a presented key whose
  signature over the nonce does not verify, are refused, and no endorsement is
  signed.
- **HTRUST-AC4.** A restarted test executor presents a new key. It refuses a
  session sent with the endorsement of its previous key, a credential sealed
  under that endorsement opens neither on the restarted executor nor with
  anything the hub holds, and a new verification runs.
- **HTRUST-AC5.** The vault client, the LLM proxy, a daemon pushing a workspace
  and the executor each refuse an endorsement without `key_binding`, and one
  with `key_binding = none` unless `allow-non-tee-managed` is set for the hub
  it came through.
- **HTRUST-AC6.** `tests/security_spec_amendments_test.py` holds this wording:
  `executor_key` names the attested key, the endorsement carries
  `key_binding`, and the binding check exists. It fails on the wording before
  this amendment.

## Executors without a TEE

A managed executor without confidential computing (macOS, `tee: false`) cannot
be endorsed for `credentials.relay` or `workspace.attach` under an untrusted hub.
The user may allow it per hub with `servers.<name>.allow-non-tee-managed = true`,
a security-critical key that the offer page names before such an executor is
rented. Its endorsement records `key_binding = none`: nothing attests its boot,
so nothing shows where its key was generated or that it stays there, and
whoever operates the machine can read what it receives. That is the risk the
key accepts, and the offer page says so. Such an executor still generates its
own key and sends only the public half (the K3 step of
[Executor-Enrollment.md §3.1.1](Executor-Enrollment.md#311-identity-domains)),
so the hub's relay role alone does not give the hub the key.

## Configuration

| Key                                    | Default                                       | Purpose                                                        |
| -------------------------------------- | --------------------------------------------- | -------------------------------------------------------------- |
| `servers.<name>.trust`                 | `trusted` self-hosted, `untrusted` commercial | The hub's trust level                                          |
| `servers.<name>.allow-non-tee-managed` | `false`                                       | Under an untrusted hub, let non-TEE managed executors get data |
| `fleet.attestation.endorsement-ttl`    | `24h`                                         | Endorsement lifetime                                           |
| `fleet.attestation.verifier`           | `false`                                       | This device claims verification requests first                 |
| `fleet.attestation.verify-on-trusted`  | `false`                                       | Also verify under trusted hubs                                 |

## Testing Strategy

- **Levels.** A repository or environment scope that raises a hub's trust is
  ignored. An org pin to `untrusted` wins over a user `trusted`. The commercial
  hub's trust cannot be raised.
- **Endorsement.** Against a mock hub and a test executor serving scripted
  reports: a valid report produces an endorsement that the vault client, the
  LLM proxy and the executor accept. A wrong measurement, a stale nonce, a
  mismatched key, a broken vendor chain, a signer outside the membership chain,
  or an expired endorsement is refused by every checker.
- **Key binding.** The acceptance criteria HTRUST-AC1 to HTRUST-AC5 under
  [Key binding](#key-binding): a key the hub generated or supplied is never
  the endorsed key, a measurement that does not cover the key generator is
  refused, the report data binds nonce, hub and key, a restart needs a new
  endorsement, and an endorsement without a binding is refused by every
  checker.
- **Misrouting.** A mock untrusted hub that routes a session to an unendorsed
  executor: the executor refuses it, and no credential is sealed to its key.
- **Offline.** With no daemon connected, a new executor stays
  `pending_endorsement` and receives nothing.
