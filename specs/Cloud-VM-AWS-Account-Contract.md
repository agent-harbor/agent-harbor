---
title: Cloud VM AWS Account Contract
status: Draft (operator decisions of 2026-11-25 are authoritative; the rest is for the driver to refine)
last_updated: 2026-11-25
related:
  - Cloud-VM-Adapters.md
  - Cloud-VM-Base-Images.md
  - Cloud-VM-Bootstrap-Wire.md
  - Vault-Account-Credentials.md
  - Credential-Minting-and-Sync.md
  - Credential-Threat-Model.md
---

<!-- cspell:words principalmapper -->

# Cloud VM AWS Account Contract

Serves: AWC-AREQ1 to AWC-AREQ10 below. Milestones:
[AWS-Provisioning-Contract.milestones.org](../milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org).

## Summary

Agent Harbor launches sessions on EC2 virtual machines on its own, with no person logging in at launch time, and
guarantees that nothing it created keeps costing money after the session. It can only do that on an AWS
account that is set up in a known way. This document is that setup, stated as a **contract**: what Agent Harbor
requires of an account (credentials, roles, tags, deadlines, a reaper, a budget guard, limits), which parts an
adopting team may choose freely, and how Agent Harbor checks that an account meets it (`ah cloud aws doctor`).

The contract is independent of any implementation. Agent Harbor ships a reference Terraform module that meets
it; Metacraft Labs applies that module to its own account (`agent-harbor-dev`) through its own Terraform
workflows; another team can apply the module, write its own CloudFormation or console setup, or adapt an
existing landing zone, and pass the same check.

## Authoritative requirements

These are the operator's decisions (2026-11-25), recorded as given.

### AWC-AREQ1: The contract is the interface, not an implementation

`ah` depends only on what this document states and `ah cloud aws doctor` can verify. It does not depend on
Terraform, on a particular account structure, on Metacraft's infra repository, or on role or resource names.
Everything not fixed here is a **parameter** (see "Parameters") that a team sets in its `ah` configuration or
that `ah` discovers from the account. The contract must stay flexible enough for teams with different needs
(one shared account or a dedicated one, default VPC or a managed network, SSO-only or federated identity,
strict service control policies).

### AWC-AREQ2: Launching needs no human login, and the long-lived secret lives only in the vault

- A session launch obtains AWS access without an interactive login. `ah` always acts through a **short-lived
  STS session** (at most one hour, named after the session) that it mints from a **credential source**.
- The credential source is the one thing the contract lets a team choose among several:
  1. **Static key plus AssumeRole (recommended default):** an IAM user whose only permission is
     `sts:AssumeRole` into the provisioner role. Its access key is held in the Agent Harbor vault as an account
     credential of kind `aws-provisioner`, rotated by `ah` on a schedule, and used only to mint sessions.
  2. **IAM Roles Anywhere:** an X.509 certificate and key in the vault exchange for sessions; no AWS secret key
     exists.
  3. **Named profile or IAM Identity Center (SSO):** for a person at a terminal, for development and for the
     one-time setup; never the unattended path.
  4. **Web identity (OIDC):** for CI that has a federated identity.
  5. **Ambient credentials:** an instance or task role on the host that runs `ah`.
- The long-lived material (the access key or the certificate key) exists only in the vault and, transiently, in
  the memory of the process that mints a session. It is never written to Terraform state or plans, to
  user-data, to a guest, to a log, or to an environment file; the credential-isolation rules of
  [Credential-Threat-Model.md](Credential-Threat-Model.md) apply to it.
- Each session carries a **session policy** that narrows the provisioner role to the session's own run tag, so
  a stolen session token cannot touch other runs' resources.
- The reference implementation supports sources 1 and 2 end to end; 3 to 5 are accepted by the credential
  resolver and checked by the doctor.

### AWC-AREQ3: Roles are defined by capability, with reference policies

The contract names the roles by what they must be able to do and must not be able to do; the policy documents
are a reference, adjustable within those limits. Role names and ARNs are parameters.

| Role                                  | Does                                                                                                                                                                                     | Must not                                                                                                                                                                                                                                            |
| ------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Provisioner** (what `ah` assumes)   | Run, describe, stop and terminate instances; create and delete security groups, key pairs, volumes, snapshots and images; manage tags; read pricing, quotas and the account's own budget | Anything in IAM or Organizations; any resource without the run tag at creation; changing or deleting a resource that lacks `ah:managed=true`; any region or instance type outside the allowlists; raising the deadline or removing the deadline tag |
| **Guest instance profile** (optional) | Whatever the session image needs from AWS (none by default)                                                                                                                              | Anything that reaches the provisioner, the reaper or billing                                                                                                                                                                                        |
| **Reaper**                            | Describe and delete `ah:managed` resources whose deadline has passed                                                                                                                     | Anything on resources without `ah:managed=true`                                                                                                                                                                                                     |
| **Budget action**                     | Attach the deny policy to the provisioner when the budget threshold is crossed                                                                                                           | Anything else                                                                                                                                                                                                                                       |

A **permission boundary** (or an equivalent service control policy) caps the provisioner regardless of what
policies are attached later. The doctor checks the effective permissions with the IAM policy simulator, not by
reading policy text.

### AWC-AREQ4: Every resource carries the same tags, set at creation, and the account enforces them

Tag keys (the prefix is a parameter, `ah:` by default): `ah:managed=true`, `ah:run=<run id>`,
`ah:session=<session id>`, `ah:deadline=<UTC RFC 3339>`, `ah:owner=<the minting principal>`, plus tags the team
adds. They are set in the create call itself (`TagSpecifications`), never afterwards. The provisioner's policy
requires them on create (`aws:RequestTag`) and permits changing or deleting only resources that carry
`ah:managed=true` (`aws:ResourceTag`). The deadline tag is the single source of truth for every cleanup layer
below.

### AWC-AREQ5: No resource outlives its deadline, through independent layers

The operator requires strong guarantees that Agent Harbor's automation cannot leak resources that incur hourly
charges. The contract states the guarantee as a bound and requires that each layer works without the others.

- **Bound:** no `ah:managed` resource exists later than its deadline plus the reaper period plus a grace
  (parameters; defaults 0, 10 minutes and 5 minutes), and the account's spend through `ah` cannot exceed the
  budget cap. The doctor prints the bound it computed for the account.
- **L1, teardown by `ah`:** the session's end terminates and deletes everything the run created, then proves it
  through the EC2 API (describe by run tag returns nothing, including volumes, network interfaces, addresses,
  snapshots, images, security groups and key pairs). A failed teardown is retried, recorded in the local
  **ledger** (every resource id created, written before the create call returns control), and reported loudly.
- **L2, the guest's own dead-man:** every instance is launched with `InstanceInitiatedShutdownBehavior=terminate`
  and a shutdown scheduled at its deadline from user-data, so a vanished client does not leave a running
  instance. Volumes are `DeleteOnTermination`.
- **L3, a reaper in the account:** a scheduled function (any implementation: a Lambda on EventBridge in the
  reference module) deletes `ah:managed` resources past their deadline, of every kind listed under L1. It
  runs without `ah`, the vault or any person, and reports what it deleted.
- **L4, a budget guard:** a monthly budget with an alert at the cap's 80 percent and an action at 100 percent
  that attaches a deny-all-create policy to the provisioner; the cap is a parameter.
- **L5, limits:** service quotas and the permission boundary bound the number of instances and vCPUs, the
  instance types, the regions, the volume sizes and the longest deadline a session may request.
- **Audit:** `ah cloud aws audit` lists every `ah:managed` resource in every allowed region, whatever its age
  and run, and every resource the ledger created that no longer exists in the ledger's closed list.

### AWC-AREQ6: An account is checked against the contract before `ah` spends money on it

`ah cloud aws doctor` checks an account against this contract and reports each requirement as pass, fail or
not applicable, with the bound of AWC-AREQ5. Its checks are read-only except the optional **canary**, which
launches the smallest instance with a five-minute deadline and a deliberately abandoned run and confirms the
reaper deletes it (it costs cents and proves L3 end to end). `ah` refuses a real launch on an account whose last
passing doctor result is older than a parameter (default 7 days) or that failed a requirement, unless the
operator overrides it for that launch by name.

### AWC-AREQ7: The tools to inspect and clean up are part of the product

`ah cloud aws audit` and `ah cloud aws reap [--run <id>|--all-expired]` (L1's retry, run by hand) are CLI
commands with a JSON mode; the ledger is a documented file; `ah` logs which layer removed a resource.

### AWC-AREQ8: The reference implementation lives in the Agent Harbor repository; each org applies it through its own workflows

The reference Terraform module (provisioner, boundary, reaper, budget, quotas, optional dedicated network) is
published in the Agent Harbor repository with documentation and variables that mirror the parameters. Metacraft
Labs applies it to a dedicated account named `agent-harbor-dev` (the account that holds the Agent Harbor
free-usage credits) through the AWS management workflows of its infra repository (`aws-create-account`,
`aws-bootstrap-*`), so that its own organization uses Agent Harbor's automation on the same terms as any other
team. The module does not create the long-lived credential (AWC-AREQ2); a documented recipe mints it outside
Terraform and stores it in the vault.

### AWC-AREQ9: No secret in Terraform state

The access key or certificate key is never an output, resource attribute or variable of the module. Anything
the module outputs is safe to print (role ARNs, tag keys, budget names, reaper name).

### AWC-AREQ10: Real AWS is used only after the local checks pass

The contract's behaviors (tags, limits, the dead-man, the reaper's decisions, the teardown proof, the doctor's
logic) are proven against local stand-ins and the IAM policy simulator before any real account is touched;
the first real run is the **proof run** of the milestones (the doctor with its canary, a deliberately
abandoned session, then one agent session), and costs are capped by the operator's approval.

## Parameters

Each has a default; a team sets what it needs.

| Parameter                          | Default                                    | Meaning                                                                                         |
| ---------------------------------- | ------------------------------------------ | ----------------------------------------------------------------------------------------------- |
| `regions`                          | `[us-east-1]`                              | Allowed regions                                                                                 |
| `network.mode`                     | `default-vpc`                              | `default-vpc`, `given` (subnet and security group ids), or `managed` (the module creates a VPC) |
| `network.ingress`                  | operator's IP only                         | Who the per-run security group admits                                                           |
| `instance_types`                   | `[t3.small, t3.medium]`                    | Allowlist                                                                                       |
| `limits.instances`, `limits.vcpus` | 4, 8                                       | Concurrent maximum                                                                              |
| `limits.max_deadline`              | 4 hours                                    | Longest deadline a session may request                                                          |
| `limits.volume_gib`                | 100                                        | Largest volume                                                                                  |
| `ami.owners`                       | the Agent Harbor image owner and Canonical | Where images may come from                                                                      |
| `tags.prefix`, `tags.extra`        | `ah:`, none                                | Tag schema additions                                                                            |
| `credential.source`                | `vault-static-key`                         | One of the five in AWC-AREQ2                                                                    |
| `credential.session_seconds`       | 3600                                       | Session length, at most 3600                                                                    |
| `reaper.period`, `reaper.grace`    | 10 min, 5 min                              | See the bound                                                                                   |
| `budget.cap`, `budget.currency`    | per team                                   | Monthly cap                                                                                     |
| `boundary.arn` or `scp`            | module-created boundary                    | Permission cap                                                                                  |
| `doctor.max_age`                   | 7 days                                     | See AWC-AREQ6                                                                                   |

## Reference module decisions

AWP4 recorded these details while it built the reference module
([`contrib/terraform/aws-session-provisioning/`](../contrib/terraform/aws-session-provisioning/README.md)).
They come in two groups. The settled details refine the requirements above
and change none of them. The items pending a manager decision describe what
the module does today where it departs from an authoritative requirement,
goes beyond one, or assumes an interface no milestone has defined yet. An
agent cannot settle those. Each one awaits the manager (`@nsp-mgr`), and
until then the module's behaviour is provisional.

### Settled details

- **The deadline tag's form.** `ah:deadline` is UTC RFC 3339 to the second
  with a `Z`, as in `2026-11-25T12:00:00Z`. The provisioner's policy and
  boundary require that form (`StringLike` `????-??-??T??:??:??Z`). The reaper
  also accepts any other valid RFC 3339 form. Reason: a policy can check a
  fixed form, but not a parsed date.
- **Changing the contract's tags.** After creation the provisioner can set,
  change or remove none of the prefix's tags. A `DeleteTags` that names no
  key is also denied, because it would remove every tag. Tags outside the
  prefix stay free on managed resources. Reason: IAM cannot compare the old
  and new deadline, so it cannot tell "raising the deadline" (AWC-AREQ3) from
  any other change, and the stricter rule covers it.
- **What the boundary enforces.** The boundary caps the provisioner at the
  actions its policy grants. It denies other regions, other instance types,
  larger volumes, images from owners outside `ami.owners`, creates without
  `ah:managed=true`, `ah:run` or a well-formed `ah:deadline`, and changes to
  unmanaged resources. The identity policy also requires `ah:session` and
  `ah:owner`. Those two are not in the boundary because all five do not fit
  IAM's 6144-character limit for a managed policy.
- **Roles Anywhere trust.** The provisioner's trust policy admits Roles
  Anywhere sessions from any trust anchor of the account in the home region
  whose certificate subject CN is the configured one. It does not name the
  module's anchor ARN, which exists only after apply: naming it would leave
  the trust policy unknown in the plan and unchecked by the policy check.
  Creating a trust anchor takes an administrator.
- **Budget scope.** By default the budget covers the account's whole spend,
  because a dedicated account's costs are session costs. A shared account can
  scope it to spend tagged `ah:managed=true`, which needs that cost
  allocation tag activated.
- **The reaper's order and report.** The reaper deletes in this order:
  instances, addresses (disassociated, then released), images, snapshots,
  volumes, network interfaces, security groups, key pairs. It waits a bounded
  time for terminations. A resource still in use after that is deferred to
  the next run, and is not counted as a failure. Each run logs one JSON
  report naming the layer (`L3-reaper`) and every resource. It publishes
  counts of deleted, deferred, failed and unreapable resources. An alarm
  fires on any failure, on any unreapable resource and on any deletion,
  because a deletion means L1 and L2 both missed the resource. Another alarm
  fires when the reaper has not run for three periods.
- **Policy checks before an account exists.** The IAM policy simulator needs
  an account. Until one exists, the module's rendered policies are checked
  with principalmapper's local evaluator, which evaluates boundaries and
  conditions. The evaluator is first checked against the documented AWS
  behaviour of each construct the policies use. The doctor (AWP3) uses the
  real simulator.

### Pending manager decision

- **The longest deadline (AWC-AREQ5 L5).** _Pending manager decision._ L5
  says the permission boundary bounds the longest deadline a session may
  request. IAM compares a condition key only with literals, so no policy can
  deny a deadline later than now plus `limits.max_deadline`, and the module's
  boundary does not. What the module does now: the reaper enforces the cap.
  A resource expires at the earlier of its deadline tag and its creation time
  plus `limits.max_deadline`. For an instance the creation time is its first
  launch, which a stop and start does not move. A managed resource whose
  deadline tag is missing or invalid expires at its creation time plus
  `limits.max_deadline`. When its kind reports no creation time (addresses,
  network interfaces, security groups), only its tag applies, and without a
  valid tag it is reported as unreapable and alarms. `ah` is to refuse a
  longer deadline before it calls AWS (AWP2). The AWP4 policy check asserts
  that IAM admits a far deadline of the right form, so it does not meet
  "a longer deadline than the cap" denied as its verification states.
- **The provisioner key's own permissions (AWC-AREQ2).** _Pending manager
  decision._ AWC-AREQ2 says the IAM user's only permission is
  `sts:AssumeRole` into the provisioner role, and that `ah` rotates its key.
  What the module does now: the user's policy and boundary grant
  `sts:AssumeRole` and `sts:TagSession` (session tags) on the provisioner
  role. An option, `credential.allow_key_self_rotation` (off by default),
  also grants the user `iam:CreateAccessKey`, `iam:DeleteAccessKey`,
  `iam:ListAccessKeys`, `iam:UpdateAccessKey` and `iam:GetAccessKeyLastUsed`
  on itself only, so that `ah` can rotate the key with the key. With the
  option off, nothing in the account lets `ah` rotate the key, so rotation
  takes an administrator.
- **The vault push interface (AWC-AREQ2, AWC-AREQ8).** _Pending manager
  decision._ The minting recipe hands the credential to
  `ah credentials push --kind aws-provisioner --account <label> --from-stdin`
  as one JSON document on stdin. That command and its payload belong to AWP1
  and do not exist yet. The recipe confines the call to one function
  (`vault_push`), which changes when AWP1 defines the interface.
- **Instance and vCPU counts (AWC-AREQ5 L5, AWC-AREQ8).** _Pending manager
  decision._ L5 says service quotas bound the number of instances and vCPUs,
  and AWC-AREQ8 lists quotas among the module's parts. Service quotas cannot
  be set below AWS's defaults, so the module sets none. What the module does
  now: an alarm fires when running on-demand standard vCPUs in the home
  region exceed `limits.vcpus`. Nothing in the account watches or caps
  `limits.instances`. The instance-type allowlist bounds each instance, `ah`
  is to enforce the counts, and the doctor is to report the quotas.
- **`iam:PassRole` of the guest role (AWC-AREQ3).** _Pending manager
  decision._ AWC-AREQ3 says the provisioner may do nothing in IAM. Launching
  an instance with an instance profile needs `iam:PassRole` of its role.
  What the module does now: when the optional guest instance profile is
  enabled (it is off by default), the provisioner's policy and boundary allow
  `iam:PassRole` of that one role, to EC2 only. The provisioner has no other
  IAM action.

## Non-goals

Other clouds (the adapter protocol's other backends reuse the shape of this contract, not its text); cost
optimisation (spot, savings plans); long-lived instances (this contract is for sessions with a deadline).

## Decisions of 2026-11-25 (operator, via the manager)

- Account: a dedicated account named `agent-harbor-dev` in the Agent Harbor organization, where the free
  usage credits were awarded; contracts stay flexible for shared accounts.
- Credential source: support both the static AssumeRole-only key and IAM Roles Anywhere; recommend the key.
- The reference module lives in the Agent Harbor repository; Metacraft Labs applies it through its infra
  repository's Terraform workflows.
- The $10 cap for the NSP11 run stays for the first real run; the standing budget of the account is set when
  the account is created.
