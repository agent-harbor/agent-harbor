---
status: Draft
last_updated: 2026-11-09
---

# Hub Trust

> **Status:** ☐ Proposed, 2026-11-09. Nothing here is implemented. The
> requirements are the operator's (2026-11-09). Its first user is the
> attestation of managed TEE executors
> ([Fleet-Balance/Compute-Remedies.md → Attestation](Fleet-Balance/Compute-Remedies.md#attestation)).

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

The trust level does not decide what a hub learns of the sessions a daemon
registers with it. Operator decision of 2026-11-18 ("The fields should be
uploaded to all hubs", [Auto-Daemonization.md](Auto-Daemonization.md)
AD-AREQ6): every hub, trusted or untrusted, receives each registered session's
prompt, working directory and repository, and serves them according to the
caller's user credentials ([Hub-User-Login.md](Hub-User-Login.md)). The trust
level governs executors and the secrets released to them, below.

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
  executor_key   SHA-256 of the executor's enrollment public key
  tee            { vendor: amd-sev-snp | intel-tdx, measurement, image: <name>@<digest>, tcb }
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
  membership chain, checked from that chain and not from the hub.
- **What a misbehaving hub gets.** A session it routes to an unendorsed executor
  starts without credentials or workspace, and every client shows the executor
  as unverified.

## Verification by the daemon

1. The hub asks the user's connected daemons to verify a new or restarted
   executor (a `verify_executor` request on the daemon's upstream connection).
   One daemon claims it. A device marked `fleet.attestation.verifier = true`, for
   example an always-on machine, claims first.
2. The daemon sends its own nonce to the executor (relayed by the hub, which
   cannot alter what the CPU signs) and receives a report whose report data
   binds the nonce and `executor_key`.
3. It verifies the report's certificate chain against the CPU vendor's root,
   fetching the vendor collateral (AMD KDS, Intel PCS) directly and not through
   the hub. It checks the launch measurement against the list of
   managed-executor image measurements, which is signed by the Agent Harbor
   release key that the daemon's build pins.
4. On success it signs the endorsement and stores it at the hub, where every
   checker can fetch it. On failure it records the reason, and the executor
   stays unverified.
5. The endorsement is renewed before it expires by repeating 2 to 4. It lapses
   when the executor restarts or rotates its key.

When no user device is online, new executors wait in `pending_endorsement`, and
the remedy that rented them says so
([Remedies.md → Lifecycle](Fleet-Balance/Remedies.md#lifecycle)).

Under a **trusted** hub the hub runs the same verification itself, and daemons
skip it unless `fleet.attestation.verify-on-trusted` is set.

## Executors without a TEE

A managed executor without confidential computing (macOS, `tee: false`) cannot
be endorsed for `credentials.relay` or `workspace.attach` under an untrusted hub.
The user may allow it per hub with `servers.<name>.allow-non-tee-managed = true`,
a security-critical key that the offer page names before such an executor is
rented.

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
- **Misrouting.** A mock untrusted hub that routes a session to an unendorsed
  executor: the executor refuses it, and no credential is sealed to its key.
- **Offline.** With no daemon connected, a new executor stays
  `pending_endorsement` and receives nothing.
