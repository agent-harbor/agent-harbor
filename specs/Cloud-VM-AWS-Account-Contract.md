---
title: Cloud VM AWS Account Contract
status: Draft (operator decisions of 2026-11-25 are authoritative; the rest is for the driver to refine)
last_updated: 2026-11-26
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
it and applies it to its own AWS environment through its infra repository (`agent-harbor/infra`); another team,
Metacraft Labs among them, can apply the module through its own workflows, write its own CloudFormation or
console setup, or adapt an existing landing zone, and pass the same check.

## Authoritative requirements

These are the operator's decisions (2026-11-25), recorded as given, with three amendments the manager
(`@nsp-mgr`) approved on 2026-11-25 when AWP4 built the reference module: the key's self-rotation permission
(AWC-AREQ2), the provisioner's one `iam:PassRole` exception (AWC-AREQ3) and where the limits are enforced
(AWC-AREQ5 L5). AWC-AREQ8's reference deployment was amended by the manager on 2026-11-25 when AWP5 was
planned (see there). AWC-AREQ8's list of the module's parts says "limit alarms" where it said "quotas", only to stay
consistent with the amended L5 (the module sets no service quota). "Reference module decisions" below says why
each was needed.

### AWC-AREQ1: The contract is the interface, not an implementation

`ah` depends only on what this document states and `ah cloud aws doctor` can verify. It does not depend on
Terraform, on a particular account structure, on any team's infra repository, or on role or resource names.
Everything not fixed here is a **parameter** (see "Parameters") that a team sets in its `ah` configuration or
that `ah` discovers from the account. The contract must stay flexible enough for teams with different needs
(one shared account or a dedicated one, default VPC or a managed network, SSO-only or federated identity,
strict service control policies).

### AWC-AREQ2: Launching needs no human login, and the long-lived secret lives only in the vault

- A session launch obtains AWS access without an interactive login. `ah` always acts through a **short-lived
  STS session** (at most one hour, named after the session) that it mints from a **credential source**.
- The credential source is the one thing the contract lets a team choose among several:
  1. **Static key plus AssumeRole (recommended default):** an IAM user whose only permissions are
     `sts:AssumeRole` into the provisioner role and, so that `ah` can rotate its key, `iam:CreateAccessKey`,
     `iam:DeleteAccessKey`, `iam:ListAccessKeys` and `iam:UpdateAccessKey` on that user itself (its own ARN,
     nothing else in IAM; a team that rotates the key by hand may withhold these four). Its access key is held
     in the Agent Harbor vault as an account credential of kind `aws-provisioner`, rotated by `ah` on a
     schedule, and used only to mint sessions.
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

| Role                                  | Does                                                                                                                                                                                     | Must not                                                                                                                                                                                                                                                                                                                                                               |
| ------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Provisioner** (what `ah` assumes)   | Run, describe, stop and terminate instances; create and delete security groups, key pairs, volumes, snapshots and images; manage tags; read pricing, quotas and the account's own budget | Anything in IAM or Organizations, except `iam:PassRole` of the guest instance profile's role to `ec2.amazonaws.com` when that profile is configured; any resource without the run tag at creation; changing or deleting a resource that lacks `ah:managed=true`; any region or instance type outside the allowlists; raising the deadline or removing the deadline tag |
| **Guest instance profile** (optional) | Whatever the session image needs from AWS (none by default)                                                                                                                              | Anything that reaches the provisioner, the reaper or billing                                                                                                                                                                                                                                                                                                           |
| **Reaper**                            | Describe and delete `ah:managed` resources whose deadline has passed                                                                                                                     | Anything on resources without `ah:managed=true`                                                                                                                                                                                                                                                                                                                        |
| **Budget action**                     | Attach the deny policy to the provisioner when the budget threshold is crossed                                                                                                           | Anything else                                                                                                                                                                                                                                                                                                                                                          |

The provisioner role has nothing in IAM except that one `iam:PassRole` (launching an instance with an instance
profile requires it), and has no statement for it at all when no guest profile is configured. The access-key
permissions of AWC-AREQ2 belong to the static key's IAM user, scoped to that user, not to the role.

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
- **L5, limits:** the permission boundary (IAM conditions) bounds the instance types, the regions and the volume
  sizes. The number of instances and vCPUs is enforced by `ah`, which refuses a launch past `limits.instances`
  or `limits.vcpus`, and reported by the doctor; the account watches both with alarms (CloudWatch or Budgets),
  because AWS does not lower service quotas below their defaults. The longest deadline a session may request
  is enforced by `ah`, which refuses a longer one before it calls AWS, and by the reaper (L3), which treats
  every resource as expiring at its creation time plus `limits.max_deadline` at the latest; IAM cannot compare
  a tag with the current time, so no policy can bound it.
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

_Amended, confirmed by the manager 2026-11-25_ (when AWP5 was planned; the reference deployment was
`agent-harbor-dev` in an Agent Harbor AWS organization, applied through Metacraft's infra repository).

The reference Terraform module (provisioner, boundary, reaper, budget, limit alarms, optional dedicated network) is
published in the Agent Harbor repository with documentation and variables that mirror the parameters. The
reference deployment is Agent Harbor's own, managed in its infra repository (`agent-harbor/infra`) through that
repository's Terraform workflows, so that Agent Harbor uses its automation on the same terms as any other team.
It takes one of two forms, both allowed by AWC-AREQ1: **variant B**, the current choice, an isolated environment
inside the `agent-harbor-prod` account, separated by its own roles, permission boundaries, IAM path and names,
tags, network and budget; or **variant A**, a dedicated member account, which needs an AWS Organization to
create it in. Metacraft Labs' infra repository is just another adopting team. The module does not create the
long-lived credential (AWC-AREQ2); a documented recipe mints it outside Terraform and stores it in the vault.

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
and change none of them. The second group were questions for the manager
(`@nsp-mgr`), because each departed from an authoritative requirement, went
beyond one, or assumed an interface no milestone had defined; the manager
answered them on 2026-11-25, and three of the answers amend AWC-AREQ2,
AWC-AREQ3 and AWC-AREQ5 L5 above.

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
- **No session tags for the static key.** The key's user has `sts:AssumeRole`
  and no `sts:TagSession`, and the provisioner's trust statement for it admits
  only `sts:AssumeRole`. `ah` narrows a session with a session policy
  (AWC-AREQ2), not with session tags, and the module's policies match
  resource and request tags (`aws:ResourceTag`, `aws:RequestTag`), never a
  session's principal tags, so session tags would add a capability nothing
  uses. The Roles Anywhere trust statement keeps `sts:TagSession`, which
  Roles Anywhere needs to set the certificate's attributes as principal tags
  (its trust condition reads `aws:PrincipalTag/x509Subject/CN`; see the
  [Roles Anywhere trust model](https://docs.aws.amazon.com/rolesanywhere/latest/userguide/trust-model.html)).
- **Budget scope.** By default the budget covers the account's whole spend,
  because a dedicated account's costs are session costs. A shared account can
  scope it to spend tagged `ah:managed=true`, which needs that cost
  allocation tag activated.
- **A boundary on every role and user** (added by AWP5, 2026-11-26). Besides
  the provisioner's boundary (the contract's cap) and the key's user's, the
  reaper role and the budget-action role each have a boundary equal to their
  own policy, so a policy attached to them later cannot widen them. Reason:
  a team that delegates IAM to a deployment role, as AWP5 variant B does in
  a shared account, requires a boundary on every role that role creates
  (`iam:PermissionsBoundary`); without these two the module could not be
  applied there. The default plan has 29 resources.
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

### Confirmed by the manager 2026-11-25

- **The longest deadline (AWC-AREQ5 L5, amended).** IAM compares a condition
  key only with literals, so no policy can deny a deadline later than now
  plus `limits.max_deadline`; that is an inherent limit, and the module's
  policy check asserts that IAM admits such a deadline. The cap is enforced
  by `ah`, which refuses a longer deadline before it calls AWS (AWP2), and by
  the reaper (L3). A resource expires at the earlier of its deadline tag and
  its creation time plus `limits.max_deadline`. For an instance the creation
  time is its first launch, which a stop and start does not move. A managed
  resource whose deadline tag is missing or invalid expires at its creation
  time plus `limits.max_deadline`. When its kind reports no creation time
  (addresses, network interfaces, security groups), only its tag applies,
  and without a valid tag it is reported as unreapable and alarms.
- **The provisioner key's own permissions (AWC-AREQ2 and AWC-AREQ3,
  amended).** Key rotation is on by default for the static-key source. The
  IAM user's policy and boundary grant `sts:AssumeRole` on the provisioner
  role and exactly `iam:CreateAccessKey`, `iam:DeleteAccessKey`,
  `iam:ListAccessKeys` and `iam:UpdateAccessKey` with its own ARN as the
  resource, nothing else in IAM. The module's switch
  `credential.allow_key_self_rotation` (default `true`) withholds the four
  for a team that rotates the key by hand, which then takes an
  administrator. The provisioner role still has nothing in IAM for this.
  The module creates no access key (AWC-AREQ9); the minting recipe creates
  the first one and refuses a second, since rotation is `ah`'s.
- **The vault push interface (AWC-AREQ2, AWC-AREQ8).** AWP1 implements
  exactly `ah credentials push --kind aws-provisioner --account <label>
--from-stdin`. The secret is read from stdin as one JSON document and
  never touches a file or an argument. The minting recipe calls it only in
  that form (its one `vault_push` function), and its test asserts the exact
  arguments.
- **Instance and vCPU counts (AWC-AREQ5 L5, amended).** AWS does not lower
  service quotas below their defaults, so the module sets none. `ah` enforces
  `limits.instances` and `limits.vcpus` and the doctor reports them and the
  account's quotas; IAM enforces what it can (the instance-type and region
  allowlists). The module watches both counts in the home region with
  CloudWatch alarms: running on-demand standard vCPUs (EC2's `AWS/Usage`
  `ResourceCount` metric) above `limits.vcpus`, and running instances (a
  Metrics Insights count of the per-instance `StatusCheckFailed` metric,
  because EC2 publishes no usage metric that counts instances) above
  `limits.instances`. Both count the home region only, and the instance
  count includes instances `ah` does not manage, so on a shared account it
  fires early, never late. AWC-AREQ8's list of the module's parts now names
  these "limit alarms" instead of "quotas", a wording change that follows
  from this answer and nothing more.
- **Known gap: the limit alarms in a shared account** (_confirmed by the
  manager 2026-11-26_). In an account that runs other workloads, such as the
  reference deployment's variant B (AWC-AREQ8), the region already exceeds
  `limits.vcpus` and `limits.instances` before any session starts, so both
  alarms are in alarm from their first evaluation and carry no signal. EC2's
  vCPU usage metric has no tag dimension, and a tag-filtered instance count
  needs an account-wide CloudWatch setting outside the module's scope. In a
  shared account the count limits therefore rest on `ah`'s enforcement
  (AWP2) and the doctor's report (AWP3) only; in a dedicated account the
  alarms work as described above. Tracked in
  [the limit-alarms issue](../issues/2026-11-26-the-aws-modules-limit-alarms-count-the-whole-region-so-they-are-always-in-alarm-in-a-shared-account.org).
- **`iam:PassRole` of the guest role (AWC-AREQ3, amended).** The one
  exception to the provisioner's "nothing in IAM": `iam:PassRole` of the
  guest instance profile's role ARN only, with the condition
  `iam:PassedToService = ec2.amazonaws.com`, in both the provisioner's policy
  and its boundary, and only when a guest profile is configured; without one
  neither document has the statement.

## Non-goals

Other clouds (the adapter protocol's other backends reuse the shape of this contract, not its text); cost
optimisation (spot, savings plans); long-lived instances (this contract is for sessions with a deadline).

## Decisions of 2026-11-25 (operator, via the manager)

- Account: a dedicated account named `agent-harbor-dev` in the Agent Harbor organization, where the free
  usage credits were awarded; contracts stay flexible for shared accounts. _Superseded by the manager on
  2026-11-25 (AWC-AREQ8 as amended): no AWS Organization is known to exist; the reference deployment is an
  isolated environment in the `agent-harbor-prod` account (variant B), with a dedicated member account
  (variant A) as the documented alternative._
- Credential source: support both the static AssumeRole-only key and IAM Roles Anywhere; recommend the key.
- The reference module lives in the Agent Harbor repository; Metacraft Labs applies it through its infra
  repository's Terraform workflows. _Amended by the manager on 2026-11-25 (AWC-AREQ8): Agent Harbor applies it
  through `agent-harbor/infra`; Metacraft is another adopting team._
- The $10 cap for the NSP11 run stays for the first real run; the standing budget of the account is set when
  the account is created.
