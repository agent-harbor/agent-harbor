---
status: Draft
last_updated: 2026-11-09
---

# Compute Remedies

> **Status:** ☐ Proposed, 2026-11-09. Serves
> [FBAL-AREQ4](Fleet-Balance.md#fbal-areq4-a-compute-deficit-can-be-remedied-with-automated-help).
> Part of the [Fleet Balance](Fleet-Balance.md) suite. Record, lifecycle,
> autonomy and spend rules: [Remedies.md](Remedies.md).

## Summary

When compute binds in a pool, its executors are full or missing while quota and
ready work wait. The catalogue recovers compute the operator already has, then
adds machines they own, then rents capacity. Rented capacity can be the Agent
Harbor platform's **managed executors**, which run as confidential-computing
guests and are attested before they receive any credential or code, or cloud
VMs on the operator's own cloud account. Rented compute is released again when
it idles.

## Catalogue

| #   | Action                       | When it is generated                                                                                                      | Highest autonomy                                      | Costs money       |
| --- | ---------------------------- | ------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------- | ----------------- |
| 1   | `compute.reclaim_disk`       | An executor in the pool is `full` because of disk                                                                         | `execute` for reclaimable data                        | No                |
| 2   | `compute.revive`             | Executors that served the pool are offline or `unknown`                                                                   | `recommend`                                           | No                |
| 3   | `compute.enroll_owned`       | The operator has signed-in machines that are not enrolled, or enrolled ones capped below their size                       | `prepare`                                             | No                |
| 4   | `compute.rent_managed`       | The pool's requirements match a managed machine class                                                                     | `execute` under the rental policy                     | Yes               |
| 5   | `compute.cloud_vm`           | A cloud VM adapter is configured with the operator's cloud account and matches the pool                                   | `execute` under the rental policy                     | Yes               |
| R1  | `release.stop_rented`        | A rented executor has had no session for `fleet.balance.release.idle` (default 20 min), with no deficit in its pools      | `execute`                                             | Saves money       |
| R2  | `release.terminate`          | A rented executor has been stopped for `fleet.balance.release.stopped` (default 7 days)                                   | `recommend`                                           | Saves money       |
| 6   | `compute.acquisition_review` | A pool was compute-bound often enough to trigger a review ([Fleet-Economics.md](Fleet-Economics.md#acquisition-reviews))  | `execute` (the review); its recommendations `prepare` | Only what follows |
| R3  | `release.retire_owned`       | An acquisition review recommends retiring an owned machine ([Fleet-Economics.md](Fleet-Economics.md#acquisition-reviews)) | `recommend`                                           | Saves money       |
| 7   | `compute.acquire`            | An acquisition review recommends buying, colocating or leasing a machine (FBAL-AREQ9)                                     | `prepare`: a prepared order in an approval request    | Yes               |

Lasting changes to the fleet, such as buying, colocating or leasing machines,
or retiring one (6, 7, R3), are not generated from a single deficit. An
[acquisition review](Fleet-Economics.md#acquisition-reviews) proposes them from
the balance history, following the workspace's compute acquisition document,
whose procedures say what agents prepare and what people do. The considerations
are in the ah-lib guide
[Acquiring-Compute.md](../../ah-lib/guides/Acquiring-Compute.md).

### 1. Reclaim disk

Disk pressure is the most common reason an executor is `full`
([Fleet-Capacity.md → Signal 1](../Fleet-Capacity.md#signal-1-host-room)). The
remedy runs the reconciler's reclamation of resources that
[Task-Resource-Management.md](../Task-Resource-Management.md#4-the-reconciler--reaper-abstract)
classes as reclaimable without consent, such as orphans and expired caches. It
then lists what needs consent, which is abandoned branches and snapshots
([Task-Resource-Management.md → Branch lifetime](../Task-Resource-Management.md#6-branch-lifetime-and-user-facing-management)),
for the operator. Deleting a branch or snapshot is never done on the fleet
manager's authority
([Manager-Agent.md → The fleet manager](../Manager-Agent.md#the-fleet-manager)).
The effect is the sessions the freed space admits.

### 2. Revive

Answers the pool's compute deficit, or its `balance:unknown:<pool>` condition
when offline executors make the pool `unknown`
([Balance-Model.md → Binding resource and state](Balance-Model.md#binding-resource-and-state)).
Lists the executors that served the pool and went offline or `unknown`, with
when they were last heard and the last key event before silence
([Fleet-Observability.md → FOBS-AREQ11](../Fleet-Observability.md#fobs-areq11-executor-health-is-its-real-presence)).
It recommends the check that event suggests. Machines are in the operator's
hands, so this stays `recommend`.

### 3. Enroll owned machines

Two cases:

- **Not enrolled.** The hub knows the devices on which the operator has signed
  in. Those whose daemon is not enrolled as an executor, or whose enrollment is
  turned off, are listed with the one command that enrolls them
  ([Executor-Enrollment.md §2.4](../Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)).
  On a device the operator accepts, the daemon turns enrollment on at its next
  connection.
- **Capped.** An enrolled executor whose configured `free_slots` is below what
  its measured footprints allow is offered a higher cap, shown with the
  footprint data behind it.

### 4. Rent managed TEE executors

The Agent Harbor platform rents **managed executors**: machines it provisions,
images and operates, billed by usage, with hard budget caps and automatic stop
when idle. The machine classes, the price book and the provisioning API are
specified in the commercial platform (`platform/specs/Platform-Commercial.md`
§3.7 "Managed Executors"; platform-private: the commercial `platform/` submodule,
not part of the open-source checkout). This section defines what the fleet
balance needs from them.

**Confidential guests.** Linux and Windows managed executors run as
confidential-computing guests (AMD SEV-SNP or Intel TDX) whose memory the host,
the cloud provider and Agent Harbor's platform staff cannot read. The operator's
code, credentials and session data are decrypted only inside a guest that has
proved its identity ([Attestation](#attestation)). macOS executors run on
dedicated Apple hardware, which has no confidential-guest mode. They are offered
as `tee: false`, the offer page says so, and they are never chosen for a pool
whose work requires `crypto.secure_enclave`.

**Choosing the class.** The option is the smallest machine class whose sessions
cover the deficit:

```text
sessions_per_executor = min(vcpus / cpu_per_session, memory / memory_per_session)
```

The footprints are the fleet's measured medians
([Balance-Model.md → Compute supply](Balance-Model.md#compute-supply-c)), and
the OS and architecture come from the pool. A larger class is offered as the
alternative.

**Steps.**

1. Accepting the option (`spend.approve`), or the
   [rental policy](#rental-policy) admitting it, provisions the executor
   through the platform API under the operator's platform login.
2. The executor boots the published image, enrolls with a one-shot bootstrap
   token ([Executor-Enrollment.md §3.7](../Executor-Enrollment.md#37-ephemeral-cloud-vm-enrollment-one-shot-bootstrap-token)),
   reports `ownership = managed` and the `crypto.secure_enclave` capability
   with its vendor, and attests.
3. Once it is [endorsed](#attestation) it joins the pool, and placement may
   send it work. The remedy is verified when it has run a session.
4. It stops when idle (the platform's auto-stop, and `release.stop_rented`
   sooner when no pool it serves has a deficit). It is terminated by
   `release.terminate` or by the operator.

### Attestation

Until an executor's attestation has been verified, it receives no session, no
credential and no workspace; a managed executor without a TEE (macOS) is
endorsed as [Hub-Trust.md → Executors without a TEE](../Hub-Trust.md#executors-without-a-tee)
says. Who verifies depends on the trust level of the hub it came through
([Hub-Trust.md](../Hub-Trust.md)):

- Under a **trusted** hub (typically self-hosted), the hub verifies.
- Under an **untrusted** hub (the commercial Agent Harbor hub always is), one of
  the operator's own daemons verifies, with its own nonce and the CPU vendor's
  root. It then signs an **executor endorsement** that authorizes the hub to
  place sessions on that executor, relay credentials to it and manage it
  ([Hub-Trust.md → Executor endorsement](../Hub-Trust.md#executor-endorsement)).
  Every party that releases a secret to the executor checks the endorsement.

The report must bind the verifier's nonce, the hub and the executor's attested
key: a key the executor generated inside the attested boot, never the
enrollment key the hub generates or a key the hub supplied
([Hub-Trust.md → Key binding](../Hub-Trust.md#key-binding), Proposed
2026-12-10). Its measurement set, which covers the boot chain up to the program
that generates that key, must be in the list of managed-executor image
measurements signed by the Agent Harbor release key. The images are built
reproducibly, so anyone can recompute the digests. A failed attestation
quarantines the executor and fails the remedy with the reason. Attestation is
repeated on every boot, when the attested key rotates and before the
endorsement expires.

### 5. Cloud VMs on the operator's account

Where the operator has configured a cloud VM adapter with their own cloud
account ([Cloud-VM-Adapters.md](../Cloud-VM-Adapters.md)), for example to spend
cloud credits, the remedy provisions executors through it. The VM enrolls with
`ownership = cloud`. Where the adapter offers confidential VM types and the pool
requires `crypto.secure_enclave`, it chooses one and the same
[attestation](#attestation) applies. The price comes from the adapter when it
reports one. Otherwise the offer says "price on the provider's page". Auto-stop
is the adapter's idle policy, which `execute` requires.

### 7. Prepared orders

An acquisition review's recommendation to add compute other than renting
becomes a prepared order (FBAL-AREQ9): vendor, lines, prices with source and
date, delivery or hosting details from the workspace's compute acquisition
document, and an expiry. It is an
[approval request](../Interactive-Login-Requests.md#approval-requests-and-session-capabilities-apr-areq1apr-areq5)
needing `spend.approve` (and `legal.approve` for a contract or lease), with a
surface prepared up to the payment. It completes on the person's confirmation
or an order confirmation Agent Harbor can verify, and is verified when the
machine enrolls (row 3). The remedy runs at `prepare`; only a session the
operator granted the payment capability and, for a contract or lease, the
signing capability completes the order itself, within those grants' limits
([Remedies.md → Spend authority](Remedies.md#spend-authority),
[Fleet-Economics.md](Fleet-Economics.md)). With the payment capability alone, a
contract or lease waits for a person holding both categories.

## Rental policy

Whether Agent Harbor rents executors on its own is a policy, off unless enabled:

```toml
[fleet.remedies.rent]
policy = "automatic"          # off (default) | offer | automatic
monthly-cap = 200             # in fleet.economics.currency; required for automatic
max-executors = 2             # rented executors held at once
classes = ["standard", "performance"]
pools = ["any", "os=windows,arch=x86_64"]
providers = ["managed"]       # managed, and/or configured cloud adapters by name
require-tee = true            # only executors that attest
```

- **Who enables it.** The user, in their user scope, for their own fleet. A
  workspace or org admin, in the DB workspace or org scope, for work in that
  workspace or org, charged to the org's billing
  ([Configuration.md → Configuration Layers and Precedence](../Configuration.md#configuration-layers-and-precedence)).
- **Security-critical.** The section is resolved by the monotonic policy floor
  ([Configuration.md → Security-critical keys](../Configuration.md#security-critical-keys-and-the-monotonic-policy-floor)).
  A repository, environment or command-line scope can only narrow it (lower the
  policy, the caps, the classes or the pools), never enable it or raise a cap.
- **`offer`** makes renting a `prepare` remedy that a person with
  `spend.approve` accepts ([Remedies.md → Spend authority](Remedies.md#spend-authority)).
  **`automatic`** runs it at `execute` within the caps, for machine classes that
  auto-stop. The spending is charged to the
  [Spend-Circuit-Breakers.md](../Spend-Circuit-Breakers.md) budgets of the scope
  that enabled it. When a cap is reached, renting falls back to `offer`.
- Stopping rented executors (R1) is always `execute`, because it saves money and
  is reversed by starting them again.

## Testing Strategy

- **Generation.** Fixture balances with a disk-full executor, an offline
  executor, an unenrolled signed-in device and a macOS pool deficit produce
  actions 1, 2, 3 and 4 respectively, ranked free first.
- **Class sizing.** Table-driven over footprints and deficits: the chosen class
  covers the deficit and does not exceed the next binding resource.
- **Rental.** Against a mock of the platform's managed-executor API and a test
  executor image: accepting provisions one executor, which enrolls with
  `ownership = managed`, attests and takes a session. Accepting without
  `spend.approve` is refused. With `policy = "automatic"` rentals run up to
  `max-executors` and `monthly-cap` and then fall back to `offer`. A repository
  scope that sets `policy = "automatic"` or raises a cap is ignored.
- **Attestation.** Covered by [Hub-Trust.md → Testing Strategy](../Hub-Trust.md#testing-strategy).
  Here: under an untrusted mock hub, a rented executor takes its first session
  only after a daemon has endorsed it.
- **Release.** A rented executor idle past `release.idle` with no pool deficit is
  stopped. One serving a pool in deficit is not.
