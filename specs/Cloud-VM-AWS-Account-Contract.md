---
title: Cloud VM AWS Account Contract
status: Draft (operator decisions of 2026-11-25 are authoritative; the rest is for the driver to refine)
last_updated: 2026-12-05
related:
  - Cloud-VM-Adapters.md
  - Cloud-VM-Base-Images.md
  - Cloud-VM-Bootstrap-Wire.md
  - Vault-Account-Credentials.md
  - Credential-Minting-and-Sync.md
  - Credential-Threat-Model.md
---

<!-- cspell:words principalmapper ROLESANYWHERE bootcmd boothook EVENTBRIDGE -->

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
  **ledger** (every resource id created, written before the create call returns control; see "The ledger"),
  and reported loudly.
- **L2, the guest's own dead-man:** every instance is launched with `InstanceInitiatedShutdownBehavior=terminate`
  and a shutdown scheduled at its deadline from user-data, so a vanished client does not leave a running
  instance. Volumes are `DeleteOnTermination`.
- **L3, a reaper in the account:** a scheduled function (any implementation: a Lambda on EventBridge in the
  reference module) deletes `ah:managed` resources past their deadline, of every kind listed under L1. It
  runs without `ah`, the vault or any person, and reports what it deleted.
- **L4, a budget guard:** a monthly budget with an alert at the cap's 80 percent and an action at 100 percent
  that attaches a deny-all-create policy to the provisioner; the cap is a parameter.
- **L5, limits:** the permission boundary (IAM conditions) bounds the instance types, the regions and the volume
  sizes; `ah` refuses a launch outside the region and instance-type allowlists or larger than
  `limits.volume_gib` first, before any create call ("Launch parameters"), so the boundary is the backstop.
  The number of instances and vCPUs is enforced by `ah`, which refuses a launch past `limits.instances`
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
commands with a JSON mode; the ledger is a documented file ("The ledger"); `ah` logs which layer removed a
resource. Their rules are recorded under "Audit and reap" below, and their arguments, JSON documents and exit
codes in [CLI/cloud-aws.md](CLI/cloud-aws.md).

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

| Parameter                                                    | Default                                                                   | Meaning                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| ------------------------------------------------------------ | ------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `regions`                                                    | `[us-east-1]`                                                             | Allowed regions                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `network.mode`                                               | `default-vpc`                                                             | `default-vpc`, `given` (subnet and security group ids), or `managed` (the module creates a VPC)                                                                                                                                                                                                                                                                                                                                                            |
| `network.ingress`                                            | operator's IP only                                                        | Who the per-run security group admits                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `instance_types`                                             | `[t3.small, t3.medium]`                                                   | Allowlist                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `limits.instances`, `limits.vcpus`                           | 4, 8                                                                      | Concurrent maximum                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `limits.max_deadline`                                        | 4 hours                                                                   | Longest deadline a session may request                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `limits.volume_gib`                                          | 100                                                                       | Largest root volume (GiB) a launch may configure or request; `[cloud.aws.limits] volume-gib`. The operator raises it for compute-heavy hosts                                                                                                                                                                                                                                                                                                               |
| `ami.owners`                                                 | the Agent Harbor image owner and Canonical                                | Where images may come from                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `tags.prefix`, `tags.extra`                                  | `ah:`, none                                                               | Tag schema additions                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| `credential.source`                                          | `vault-static-key`                                                        | One of the five in AWC-AREQ2: `vault-static-key`, `roles-anywhere`, `profile`, `web-identity`, `ambient`. Compatibility rule (the manager, 2026-11-27): with no `[cloud.aws.credential]` table, the default applies whenever the vault holds a credential of kind `aws-provisioner`, whatever its name; otherwise the legacy chain runs as `legacy-ambient (not contract-conformant)`, which the doctor fails (see "Credential details" → "Configuration") |
| `credential.session_seconds`                                 | 3600                                                                      | Session length, 900 to 3600                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `credential.rotate_after_days`                               | 30                                                                        | `vault-static-key` only: a vault key older than this is rotated before a session is minted; `0` turns automatic rotation off                                                                                                                                                                                                                                                                                                                               |
| `credential.role_arn`                                        | the vault credential's `role_arn`                                         | The provisioner role the session assumes (for `profile` and `ambient`, the role that narrows the session)                                                                                                                                                                                                                                                                                                                                                  |
| `credential.vault_name`                                      | none (found by kind)                                                      | Optional pin: the vault credential the two vault sources read. Without it they use the vault's only credential of kind `aws-provisioner`, whatever its name; with several, it is required, and a launch without it is refused with an error naming them all. A pin the vault does not hold is an error naming it (see "Credential details" → "Configuration")                                                                                              |
| `credential.profile`                                         | `AWS_PROFILE`, else `default`                                             | The shared profile of the `profile` source                                                                                                                                                                                                                                                                                                                                                                                                                 |
| `credential.region`                                          | the vault credential's `region`                                           | Where sessions are minted                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| `credential.roles_anywhere.role_arn`                         | none (required for `roles-anywhere`)                                      | The entry role the certificate maps to; it assumes the provisioner role                                                                                                                                                                                                                                                                                                                                                                                    |
| `credential.roles_anywhere.trust_anchor_arn`, `.profile_arn` | the vault credential's                                                    | Override the certificate's trust anchor and profile                                                                                                                                                                                                                                                                                                                                                                                                        |
| `credential.web_identity.token_file`, `.role_arn`            | `AWS_WEB_IDENTITY_TOKEN_FILE`; `credential.role_arn`, else `AWS_ROLE_ARN` | The OIDC token file and the role of the `web-identity` source                                                                                                                                                                                                                                                                                                                                                                                              |
| `reaper.period`, `reaper.grace`                              | 10 min, 5 min                                                             | See the bound                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `budget.cap`, `budget.currency`                              | per team                                                                  | Monthly cap                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `boundary.arn` or `scp`                                      | module-created boundary                                                   | Permission cap                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `doctor.max_age`                                             | 7 days                                                                    | See AWC-AREQ6; `[cloud.aws.doctor] max-age-days` ("The doctor")                                                                                                                                                                                                                                                                                                                                                                                            |

## Credential details

AWP1 recorded these details while it built the credential resolver and the vault credential. They refine
AWC-AREQ2 and the parameters above and change no authoritative requirement.

### Configuration

The `credential.*` parameters are read from `[cloud.aws.credential]` of the host's own configuration, never a
workspace's, because they decide what a launch may spend. Keys are kebab-case in the file (`session-seconds`;
`_` is accepted too), with nested tables for the two sources that need one (`roles-anywhere`,
`web-identity`). An unknown or mistyped key is an error that names it, so a typo never selects another source.

`credential.source` follows a **compatibility rule**, which the manager decided on 2026-11-27 (it answers the
open question of 2026-11-26):

1. With a `[cloud.aws.credential]` table, its `source` is used; a table without `source` selects the contract's
   default, `vault-static-key`, whatever the vault or the environment holds.
2. With no table, the contract's default `vault-static-key` still applies whenever the vault holds a
   credential of kind `aws-provisioner`, whatever its name (see "Which vault credential" below). The vault
   is checked before anything in the environment, so a host that also exports `AWS_ACCESS_KEY_ID` still
   launches through the vault credential's narrowed session. The kind is sealed inside the credential, so a
   launcher first reads the vault's object ids, which are not secret and answer for a locked vault too: a
   vault holding any credential of service `aws` may hold one of the kind, and must then unlock without a
   prompt; a launch that cannot unlock it is refused rather than sent through another source. Once
   unlocked, the kind decides. Such a launch is also refused when any object under an id of service `aws` is not the
   credential its id stands for ([Extensions](Extensions.md)): rule 3 never applies to such a vault, and
   the error names the object to save again.
3. With no table and no such credential (or no vault on the device), the adapter keeps the credential chain it
   had before this contract (environment, shared files, instance role; `Cloud-VM-Adapters.md`,
   "Credentials"), so the mock-cloud lanes and a developer's existing setup keep working. That chain mints no
   session and is not narrowed to the run tag, so it does not meet AWC-AREQ2: the adapter names it
   `legacy-ambient (not contract-conformant)` as its resolved credential source, a stable label in the launch
   log (a warning when the adapter is built and on every launch), and `ah cloud aws doctor` fails the
   credential requirement for it, so the doctor gate of AWC-AREQ6 refuses a real launch on such a host unless
   it is overridden by name.

**Which vault credential** (the manager's decision of 2026-11-27, answering AWP1's review): the two vault
sources, and rule 2, find the credential by its **kind**, `aws-provisioner`, not by its name, because the
contract's own recipe seals it under the operator's label (`ah credentials push --kind aws-provisioner
--account <label>`).

- Exactly one credential of the kind in the vault: it is used.
- Several: `credential.vault_name` must name one. Without it the adapter is not built: the error names every
  credential of the kind and says to set `vault-name` in `[cloud.aws.credential]`, and no STS or EC2 call is
  made. This applies with no table too, since rule 2 cannot choose among them.
- `credential.vault_name` set: that credential is used, whatever else the vault holds; a name the vault does
  not hold is an error naming it, again before any call.
- None: with no table, rule 3; with a vault source configured, an error saying how to add one.

The choice is made when the adapter is built. To learn the kinds, the adapter opens the vault's credentials of
service `aws` and parses only their name, service and kind; no secret is kept. `credential.source` also
accepts `env`, `file`,
`imds` and `auto`, which select the legacy chain explicitly; the launch log names them `legacy env`,
`legacy file`, `legacy imds` and `legacy auto`.

Service endpoints may be overridden with the AWS SDKs' standard variables `AWS_ENDPOINT_URL_STS`,
`AWS_ENDPOINT_URL_IAM` and `AWS_ENDPOINT_URL_ROLESANYWHERE`
([SDK reference](https://docs.aws.amazon.com/sdkref/latest/guide/feature-ss-endpoints.html)); the tests use
them to reach recording endpoints.

### The minted session

Every session is requested with:

- `RoleSessionName` = `ah-<session id>`, with characters STS does not accept replaced by `-`, cut to 64;
- `DurationSeconds` = `credential.session_seconds` (900 to 3600; a value outside is refused when the adapter
  is built, before any call);
- `Policy`, the **session policy**: creates only with `<tags.prefix>run=<run id>` in the request
  (`aws:RequestTag`); `ec2:CreateTags` only inside a create call (`ec2:CreateAction`); the resources a launch
  merely references (image, subnet, security group, key pair) allowed as references; changes and deletes only
  on resources that carry the run tag (`aws:ResourceTag`); and account-wide reads. The run id is restricted to
  letters, digits and `_.:/=+@-`, so it can never be read as a policy variable or a wildcard. The document is
  at most 2048 characters (STS's limit) and can only narrow the provisioner role, never widen it.

Every launch mints its own session, also through the one adapter the daemon shares between launches. The run id
is the launch's instance lease id (`lease-<bootstrap token id>`), which a retried create of the same launch
shares, so a retry stays inside its run; the session id is the session the lease records, or the lease id when
it records none. The launch's create and its teardown by the operations worker run under that session. Calls
the adapter makes for no launch (image resolution, garbage collection, the reconciler) mint under a run id and a
session id the adapter generates once when it is built, and so does a launch `ah agent start` makes with no
daemon (`--vm-orchestrator aws-ec2`), which builds an adapter of its own for the create and another for the
teardown. Each session is minted on its first request and again
shortly before it expires (five minutes, at most a quarter of the session).

### How each source mints

| Source             | Exchange                                                                                                                                                  |
| ------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `vault-static-key` | `AssumeRole`, signed with the vault's access key                                                                                                          |
| `roles-anywhere`   | `CreateSession`, signed with the vault's certificate key (`AWS4-X509-ECDSA-SHA256` or `AWS4-X509-RSA-SHA256`), then `AssumeRole` signed with that session |
| `profile`          | the shared-profile chain (static keys, `credential_process`, an SSO or `aws login` profile through `aws configure export-credentials`), then `AssumeRole` |
| `web-identity`     | `AssumeRoleWithWebIdentity` with the token file, unsigned                                                                                                 |
| `ambient`          | the ECS task role (`AWS_CONTAINER_CREDENTIALS_*`) or the EC2 instance role (IMDSv2), then `AssumeRole`                                                    |

**Roles Anywhere is role-chained.** `CreateSession` accepts no session policy and no session name
([reference](https://docs.aws.amazon.com/rolesanywhere/latest/userguide/authentication-create-session.html)),
so a Roles Anywhere session alone could not carry the run-tag narrowing of AWC-AREQ2. The certificate maps to
an **entry role** (`credential.roles_anywhere.role_arn`) whose only permission is `sts:AssumeRole` into the
provisioner role, the counterpart of the static key's IAM user. An entry role equal to the provisioner role is
refused.

**`profile` and `ambient` without `credential.role_arn`** use the identity's own temporary credentials as they
are, neither narrowed nor renamed, and the log says so. They are for a person at a terminal (source 3 is never
the unattended path) and for a host that already has a role; setting `credential.role_arn` gives them the
narrowed, named session of the other sources.

### The vault credential

An `aws-provisioner` credential is a **named service credential** of the personal vault, service `aws`, sealed
like every vault object: its own per-secret key under the vault key, and an entry in the sync state, so
`ah credentials push` and `pull`, the vault's merge and its custody rules apply to it unchanged. The sealed
JSON payload keeps the secret half only in `secret` (the secret access key, or the certificate's private
key). The rest is metadata, which `ah credentials aws show` prints: account id, role ARN, region, key id (the
access key id, or the certificate's decimal serial), `created_at`, `rotated_at`, and for a certificate the
certificate, the trust anchor ARN and the profile ARN. A long-term key id (`AKIA…`) is required; a session key
(`ASIA…`) is refused. The Extras injector and the endpoint brokers refuse this kind: only the minting process
reads the secret.

`ah credentials push --kind aws-provisioner --account <label> --from-stdin` (the manager's interface above)
reads one JSON document from standard input: `account_id`, `role_arn`, `region` (default `us-east-1`) and
either `access_key_id` with `secret_access_key`, or `certificate_pem` and `private_key_pem` with
`trust_anchor_arn` and `profile_arn`. It seals the credential under `<label>`, then pushes like every vault
object; with `--dry-run` it validates the document and seals nothing. `ah credentials aws add <name>` is the
interactive equivalent (the secret from `AH_AWS_SECRET_ACCESS_KEY`, `--secret-stdin` or `--private-key-file`,
never from a flag), `ah credentials aws show <name>` prints the metadata, and `ah credentials aws rotate
<name>` rotates the key.

### Rotation

`ah` rotates the static key with the key itself, through the user's own four permissions of AWC-AREQ2. No
`UserName` is sent, so IAM acts on the user that signed the request
([reference](https://docs.aws.amazon.com/IAM/latest/APIReference/API_CreateAccessKey.html)), and
`sts:GetCallerIdentity`, which verifies a key, needs no permission. The order:

1. `GetCallerIdentity` with the old key: it works, and names its principal and account.
2. `ListAccessKeys` (the signing user's keys): the user must hold fewer than two (a user already holding two is
   refused before anything is created or deleted).
3. `CreateAccessKey`.
4. `GetCallerIdentity` with the replacement, retried a few times for IAM's propagation delay: it must answer as
   the same principal.
5. Replace the vault entry.
6. `DeleteAccessKey` of the old key, signed with the replacement.

A replacement that does not verify, or that the vault refuses, is deleted again and the old key stays in the
vault. A failed deletion of the old key leaves a working vault and is reported with the old key's id. A
rotation requested before the entry last changed (another device rotated it first) does nothing;
`ah credentials aws rotate --max-age-days <n>` rotates only a key older than `n` days by the same rule.
`iam:UpdateAccessKey` is granted but unused: the old key is deleted once the replacement is stored, so there is
no window in which deactivating it first would help.

**Automatic rotation at mint time** is how `ah` rotates "on a schedule" without a scheduler. Every time it mints
a session from the static key (a launch, and each refresh of a long-lived adapter), it compares the key's age
(`rotated_at`, else `created_at`) with `credential.rotate_after_days` (default 30; `0` turns it off) and
rotates an older key by the sequence above before minting, so the session is minted with the new key. Thirty
days bounds a stale copy of the key (a backup, a retired device) to a month for about five IAM calls a month. A
rotation that fails for any reason keeps the old key, **logs a warning that names the failure, the key's
masked id and its age**, and the launch proceeds with the old key, which still works: a housekeeping step must
not stop work. The next mint tries again. Log lines name a key only masked (`AKIA…WXYZ`). Only the static key
rotates this way; a Roles Anywhere credential is renewed by issuing a new certificate and adding it again.

## Tags and the deadline

AWP2 recorded these details while it put the tags of AWC-AREQ4 on what the adapter creates and enforced the
longest deadline and the instance and vCPU limits of AWC-AREQ5 L5. They refine those requirements and change none of them.

- **Which create calls tag what.** Every resource is tagged in the call that creates it (`TagSpecification.N`),
  never by a later `CreateTags`. `RunInstances` tags the `instance`, its `volume`s and its
  `network-interface`; `CreateImage` tags the `image` and its `snapshot`s; `CreateSecurityGroup` tags the
  run's own `security-group` ("Launch parameters" below). The key pair and subnet a launch uses are configured
  ones it only references, as is a configured security group.
- **The values.** `managed` is `true`; `run` is the run id the launch's session is narrowed to (the launch's
  instance lease id, see "The minted session"); `session` is the session id the STS session is named after;
  `owner`, "the minting principal", is the principal STS returned for the launch's session
  (`AssumedRoleUser/Arn`, `arn:aws:sts::<account>:assumed-role/<role>/ah-<session id>`); `deadline` is the
  deadline described in the next three items, in the fixed form of "The deadline tag's form", its sub-second part dropped. A tag the caller passes under the contract's prefix is
  replaced by the contract's value, so no key appears twice.
- **Only minted sessions.** The tags and the cap below apply on an adapter that mints sessions. The legacy
  chain (`legacy-ambient`) names no run and tags nothing of the contract's, as before: it is not
  contract-conformant (AWC-AREQ2). A `profile` or `ambient` source without `credential.role_arn` passes the
  identity's own credentials through without an `AssumeRole`, so it has no session principal and its creates
  carry no `owner` tag.
- **The longest deadline.** A deadline a caller explicitly requests that is later than the request time
  plus `limits.max_deadline` is refused, with a diagnostic naming `limits.max_deadline`, the latest deadline
  it allows and the request time, when the shared adapter is narrowed to the launch: before any STS or EC2
  call of that launch. A deadline exactly at the cap is accepted. The request time is when the launch is
  narrowed (the operations worker's create, or the launcher's inline create), never an earlier session start.
  No caller requests an explicit deadline today (the adapter's `with_deadline`); the REST launch passes the
  session's lifetime deadline, already clamped, instead (next item), and the adapter clamps it again as a
  defence in depth. `limits.max_deadline` is `[cloud.aws.limits] max-deadline`
  in the host's configuration (`Configuration.md`).
- **A session's lifetime deadline** (its launch plus the deployment's maximum session lifetime, 24 hours by
  default; Executor-Enrollment §3.1.1 D5) beyond the cap is clamped to the request time plus
  `limits.max_deadline` (4 hours by default, `[cloud.aws.limits] max-deadline`) where it is decided, before the
  session's instance lease and token are recorded, and that effective deadline is what the launch log (`the
session's lifetime deadline is beyond what its substrate admits`, with both values), the instance lease's
  `expires_at`, the session's token and SVID, the REST launch response (`session_deadline_unix`) and the
  `ah:deadline` tag report, so no caller is told 24 hours while the instance is terminated at 4; only a
  deadline a caller explicitly requests above the cap is refused (the manager's decisions of 2026-12-04; no
  `ah` command shows a session's deadline today).
- **The instance and vCPU limits** (AWC-AREQ5 L5 as amended). On an adapter that mints sessions, a launch
  counts, after its deadline is settled and before its `RunInstances`, the account's `<tags.prefix>managed=true`
  instances in the launch's region from the account itself: `DescribeInstances` filtered by that tag and by the
  states `pending`, `running` and `stopping`, every page (`NextToken`), so instances of other runs and other
  hosts count and nothing local is trusted. Their vCPUs are the `defaultVCpus` that `DescribeInstanceTypes`
  reports for each type present and for the requested type, in one request. The launch is refused, with no
  create call and a diagnostic naming `limits.instances` or `limits.vcpus`, the current count with the
  instances counted, and the request, when one more instance would exceed `limits.instances` or the requested
  type's vCPUs would take the total past `limits.vcpus`; a launch that reaches a limit exactly proceeds.
  `stopped`, `shutting-down` and `terminated` instances do not count (EC2's own vCPU quota counts running
  instances). A count that cannot be taken (a describe fails, or a type's vCPUs are not reported) refuses the
  launch rather than admitting it blind. The session policy's account-wide reads (`ec2:Describe*`) and the
  provisioner's `Describe` statement already allow both calls. The limits are `[cloud.aws.limits] instances`
  and `vcpus` in the host's configuration (4 and 8 by default). The same count, with the limits, is what the
  doctor reports (`AwsEc2Orchestrator::limit_usage`). Two launches racing past one count can both proceed:
  EC2 offers nothing that serialises them, and the account's limit alarms are the backstop. The legacy chain
  tags nothing as managed and checks no limit, as for the tags.
- **A launch that names no deadline** takes the request time plus `limits.max_deadline` as its deadline (the
  manager's decision of 2026-12-03), so callers that set none keep working on a conformant account while nothing
  outlives the cap, whereas refusing them would break existing callers for no safety gain and the lease's own
  fallback (creation plus the maximum session lifetime, 24 hours by default) exceeds the cap; the launch log
  says so (`the launch requested no deadline: its deadline defaults to the request time plus
limits.max_deadline`, with the run and the deadline) and the `ah:deadline` tag carries that value.

## Launch parameters

AWP2 recorded these details while it put the launch parameters of AWC-AREQ5 L2 and L5 into the adapter
(`crates/ah-cloud-vm/src/aws_launch_contract.rs`). Like the tags, they apply on an adapter that mints
sessions; the legacy chain (`legacy-ambient`) is unchanged and applies none of them.

- **Allowlists.** `regions` and `instance_types` are `[cloud.aws.limits] regions` and
  `[cloud.aws.limits] instance-types` in the host's own configuration (`Configuration.md`), never a
  workspace's, and a launch cannot override them. A launch whose region or instance type is outside them is
  refused before any create call (and before any EC2 call), with a diagnostic naming the key to change. The
  defaults (`[us-east-1]`, `[t3.small, t3.medium]`) are deliberately small: larger types will be wanted, and an
  operator raises `instance-types` (and adds regions) in the host's configuration. A launch sized by CPU count
  (`m5.xlarge`, `m5.2xlarge`) is refused under the defaults rather than silently downsized.
- **Volume size.** `limits.volume_gib` is `[cloud.aws.limits] volume-gib` (default 100) in the host's own
  configuration, never a workspace's. A contract launch whose root volume is larger, whether the host
  configures it (`[cloud.aws] root-volume-size-gb`) or the launch requests it (its launch options or its disk
  size), is refused before any create call (no per-run security group, no `RunInstances`), with a diagnostic
  naming the key. A volume exactly at the limit is admitted. The permission boundary's volume-size condition
  stays the backstop, not the first line. Known limitation: a launch that names no size keeps the image's own
  root volume, whose size is not known before the image is resolved, and `ah` does not check it; for such a
  launch the permission boundary's condition is the only bound. The default suits the contract's small instance types; the operator raises it for
  compute-heavy hosts. (Added 2026-12-05 by the manager.)
- **Terminate on shutdown.** Every contract launch sets `InstanceInitiatedShutdownBehavior=terminate`,
  whatever its caller asks. This includes the plain base launch of a starting-point bundle delivery (NSP7),
  whose builds run over the SSH channel and which without the contract keeps EC2's default (`stop`): under the
  contract a guest power-off ends that instance too.
- **Volumes `DeleteOnTermination`.** A contract launch always sends the root volume's mapping
  (`BlockDeviceMapping.1` on the AMI's `rootDeviceName`, so it describes the image first) with
  `Ebs.DeleteOnTermination=true`, rather than trusting the AMI's mapping; the network interface a public-IP
  choice creates carries `DeleteOnTermination=true` as before.
- **The guest's dead-man.** Every contract launch's user data, on the session image's path, the plain base
  path and a plain user-data launch alike, carries a cloud-init `bootcmd` (it runs on every boot) that writes
  the deadline to `/var/lib/ah-deadman/deadline` (when that file is missing or belongs to another instance,
  as in an image made from an earlier one) and starts a transient unit that powers the machine off once the
  clock reaches the deadline the file holds, re-reading it every 10 seconds; an unreadable deadline powers it
  off too. The deadline is the one value the `ah:deadline` tag carries, resolved once per launch. A
  `#cloud-config` document gains the entry, keeping its other keys (the session image's reader takes
  `write_files[0].content`); a `#!` script or a `#cloud-boothook` becomes a MIME multi-part document with a
  `#cloud-config` part; any other user data is refused. The result is held to AWS's 8 KiB in-band limit like
  every launch document. Because the deadline is kept in one file on the guest, a later extension that keeps
  an instance alive while work is scheduled could renew it by replacing that file atomically (with the
  `ah:deadline` tag); nothing renews it today.
- **The per-run security group.** A contract launch with no configured `security-group-ids` (the contract's
  `network.mode = default-vpc`) creates its run's own group, `ah-run-<run id>`, in the VPC of the configured
  subnet (`DescribeSubnets`), else the default VPC, tagged in `CreateSecurityGroup` with the contract's tags,
  and launches in it alone. It admits TCP 22 from the CIDRs of `[cloud.aws.network] ingress` only (the plain
  base path is reached over SSH; the session image's guest dials out): empty by default, in which case the
  group admits nothing and a plain base launch is refused before any AWS call, naming the key; `ah` never
  guesses the operator's address and refuses a CIDR of prefix 0. Configured `security-group-ids`
  (`network.mode = given`) are used as they are and no group is created. A retried create of the same launch
  finds the group by its name and run tag instead of making a second one. A launch that fails after the group
  was created deletes it again; teardown deletes it once the instance is gone (next section).
- **The group in the ledger.** The group a launch creates is appended to the run's ledger ("The ledger" below)
  by its create call, like the instance, before the launch goes on; the ledger is checked writable before the
  group is created. Its deletion (by a failed launch, or by the teardown's verification) closes it there, and a
  refused deletion is recorded as `teardown-failed`, so the group stays open until it is gone.

## Teardown verification

After a session's instance is terminated (a session's teardown, the operations worker's delete or the daemon
launcher's inline `CloudVmSessionLauncher::teardown`, runs the ledger's teardown,
`AwsEc2Orchestrator::teardown_run`, first: "The ledger" below), its run's teardown is finished and proven
(AWC-AREQ5 L1) by `AwsEc2Orchestrator::verify_run_teardown`, under the launch's own session narrowed to the
run:

- Each attempt describes every kind by the run tag (`tag:ah:run=<run id>`): instances (one in state
  `terminated` is gone), volumes, network interfaces, addresses, snapshots and images (`Owner=self`),
  security groups and key pairs. An attempt that finds nothing proves the teardown.
- Otherwise, once no instance of the run remains, the run's security groups are deleted (EC2 refuses with
  `DependencyViolation` while an instance uses one), and the run is described again after a pause that
  doubles (eight attempts, 2 s doubling to 30 s by default, about two and a half minutes). Each deletion is
  closed in the run's ledger, or recorded there as `teardown-failed`.
- After the last attempt the report names every remaining resource by kind and id and the last errors, and
  is logged as an error.
- The instance's own termination result is reported as it is and recorded first (the lease is marked
  terminated before the verification runs); a security group that cannot be deleted, or anything else that
  remains, is reported separately and never turns the instance's teardown into a failure.
- The session's end status carries the result: the delete operation's result is
  `{"teardown": {"run", "verified", "attempts", "remaining": [{"kind", "id"}], "errors"}}`; the inline
  teardown returns the same report to its caller. The legacy chain (no run) verifies nothing and keeps its
  plain `delete_vm`.

## The ledger

AWP2 recorded these details while it implemented the ledger of AWC-AREQ5 L1. They refine that requirement and
change none of the others.

- **Who keeps one.** An adapter that mints sessions (the run it is narrowed to names the ledger). The legacy
  chain and an adapter on fixed credentials name no run, tag nothing of the contract's and keep no ledger;
  they are not contract-conformant (AWC-AREQ2).
- **Location.** One file per run: `<state>/cloud/aws/ledger/<run>.jsonl`, where `<state>` is Agent Harbor's
  per-user state directory (`AH_HOME` when set, else the state root of
  [Local-State-Channels.md § State roots](Local-State-Channels.md#state-roots), e.g.
  `~/.local/state/agent-harbor/` on Linux) and `<run>` is the run id the launch's session is narrowed to (its
  `ah:run` tag, the launch's instance lease id), every byte outside `[A-Za-z0-9_-]` written as `%XX`. The
  directory is `0700` and the file `0600` on Unix. It is a state file, not a setting: no configuration key
  moves it.
- **Format.** JSON Lines, UTF-8, one record per line, each line ending in `\n`; records are only ever
  appended. Every record has `v` (the format version, `1`), `event`, `run`, `kind` (the EC2 resource type
  as `TagSpecification` names it: `instance`, `volume`, `network-interface`, `image`, `snapshot`,
  `security-group`), `id`,
  `region`, `at` (UTC, RFC 3339, whole seconds) and `call` (the EC2 action). `event` is one of:
  - `created`: the run created the resource; `call` is the create (`RunInstances`, `CreateImage`,
    `CreateSecurityGroup`), `session`
    the session id the STS session is named after, and `parent` the instance a volume or network interface
    was created with, or an image was made from.
  - `closed`: the resource was removed; `call` is the delete (`TerminateInstances`, `DeregisterImage`,
    `DeleteSecurityGroup`, and the reap's other deletes) and
    `layer` the layer that removed it (`teardown` for `ah`'s own teardown, `reap` for `ah cloud aws reap`).
    The `closed` records are the ledger's **closed list**.
  - `teardown-failed`: removing it failed (`call`, `layer`, and `error` the failure); it stays open.

  ```json
  {"v":1,"event":"created","run":"lease-0f3a","kind":"instance","id":"i-0abc","region":"eu-west-1","at":"2026-12-04T10:00:00Z","call":"RunInstances","session":"sess-71"}
  {"v":1,"event":"closed","run":"lease-0f3a","kind":"instance","id":"i-0abc","region":"eu-west-1","at":"2026-12-04T11:02:13Z","call":"TerminateInstances","layer":"teardown"}
  ```

  A field with no value (`session`, `parent`, `layer`, `error`) is left out.

- **What a create records.** `RunInstances`: the instance and every volume (`blockDeviceMapping`) and network
  interface (`networkInterfaceSet`) its response names, as one append; a `pending` instance's response may
  name no volume yet. `CreateSecurityGroup`: the run's own group ("Launch parameters"). `CreateImage`: the image. Its response does not name the image's snapshots, so they
  are not in the ledger; the teardown's describe by run tag is what finds them (and anything else the ledger
  does not hold).
- **Durability.** Before the create call is sent, the ledger's directory is created (each new directory synced
  into its parent) and checked: the file name must fit the file system's 255-byte name limit (a legal run id
  can exceed it once escaped), and the directory must admit the file (an existing ledger is opened for
  appending, a new one is probed by creating and removing a scratch file beside it). A ledger that cannot be
  written thus refuses the launch before AWS creates anything; a launch refused or failed before its create
  leaves no file. A create's records are written in one `write`
  and synced (`fdatasync`) after AWS answered and before the create returns control; when the append creates
  the file, its directory is synced too. If that append fails, the resources exist and carry the run's tags,
  and the create fails with an error naming their ids rather than returning as if the ledger held them.
- **A torn line.** A crash in the middle of an append can leave a last line without its `\n`, or a line that
  does not parse. No such line was ever acknowledged (a create returns only after its line, newline included,
  is synced), so a reader skips it and reports how many it skipped; the lines before it are intact, because
  nothing rewrites them. The next append starts on a new line.
- **Who reads it.** The run's teardown (`AwsEc2Orchestrator::teardown_run`, which every session teardown
  runs: the operations worker's delete, and the daemon launcher's inline `CloudVmSessionLauncher::teardown`
  alike, through one shared step, never `delete_vm` on the shared adapter): it terminates every instance the ledger holds open, and the lease's instance
  when the ledger does not hold it, then deregisters every open image, each in the region it was created in,
  and appends a `closed` record for each one removed (an instance closes the volumes and network interfaces
  created with it, which EC2 deletes with the instance) or a `teardown-failed` one; a failure keeps the
  session's delete retrying. Any delete through the adapter of the run (`delete_vm`, `delete_image`) closes
  its entry the same way. A resource is **open** when a `created` record names it and no `closed` record
  does: what the run still owns as far as the ledger knows, which the audit (AWC-AREQ5 "Audit") reports.
  `ah cloud aws audit` reads every ledger in the directory, and `ah cloud aws reap` closes what it removes in
  the run's ledger ("Audit and reap").
  The teardown does not delete the run's security group: EC2 refuses that until the instance has finished
  terminating, which would keep the delete retrying. The verification that follows it deletes the group and
  closes it ("Teardown verification").

## The doctor

AWP3 recorded these details while it built `ah cloud aws doctor` and its launch gate (AWC-AREQ6;
`crates/ah-cloud-vm/src/aws_doctor.rs`, `aws_doctor_gate.rs`; the command is
[CLI/cloud-aws.md](CLI/cloud-aws.md)). They refine AWC-AREQ6 and change no other requirement.

- **Two identities.** The provisioner may do nothing in IAM (AWC-AREQ3), so it cannot call the policy simulator
  or read the reaper, the budget or the role. The doctor therefore uses two identities. The **adapter** the host
  launches through (its configured credential source) mints its session for the credential check and makes the
  EC2 reads (the limits' count, the network, the managed images and snapshots) and the canary, as a launch would.
  The **auditor**, the operator's own identity from the default chain (environment, shared profile or SSO: source 3
  of AWC-AREQ2, "for a person at a terminal ... and for the one-time setup"), makes the rest: STS
  `GetCallerIdentity`, IAM `GetRole` and `SimulatePrincipalPolicy`, Lambda `GetFunction`, EventBridge
  `ListRuleNamesByTarget` and `DescribeRule`, Budgets `DescribeBudget` and `DescribeBudgetActionsForBudget`, and
  Service Quotas `GetServiceQuota`. All are reads (the manager's condition of 2026-12-05; a test fails on any
  other action the operator identity calls). Each check names the identity it ran as (`identity`: `operator`,
  `provisioner`, `operator+provisioner` or `local`), and the report names both (`operator_identity`, the caller's
  ARN; `provisioner_identity`, the session's principal or the credential source's label). Both honour the AWS SDKs' endpoint variables
  (`AWS_ENDPOINT_URL_IAM`, `_STS`, `_LAMBDA`, `_EVENTBRIDGE`, `_BUDGETS`, `_SERVICE_QUOTAS`; EC2's
  `AWS_EC2_ENDPOINT`).
- **The checks**, in this order, each `pass`, `fail` or `not-applicable` with a summary, details and, for a
  failure, a remedy:

  | Id                    | Requirement    | Passes when                                                                                                                                                                                                                                                                                                                                                                                                                                       |
  | --------------------- | -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
  | `credential-source`   | AWC-AREQ2      | The adapter resolves a source that mints a session narrowed to the run, and minting it succeeds. It fails for `legacy-ambient (not contract-conformant)` (no `[cloud.aws.credential]` table and no `aws-provisioner` credential in the vault), for the explicit legacy sources, for fixed credentials, and for `profile` or `ambient` without `credential.role-arn`; the remedy names the vault credential and the `[cloud.aws.credential]` table |
  | `role-capabilities`   | AWC-AREQ3      | The policy simulator allows a launch with every contract tag and the terminate of a managed instance, and denies IAM actions (create a role or user, widen, attach to or remove the boundary of the own role, pass another role) and Organizations                                                                                                                                                                                                |
  | `permission-boundary` | AWC-AREQ3      | The provisioner role carries a permission boundary, the one `[cloud.aws.boundary] arn` names when it is set; `not-applicable` with `boundary.scp = true`                                                                                                                                                                                                                                                                                          |
  | `tag-enforcement`     | AWC-AREQ4      | The simulator denies a launch without the deadline, the managed or the run tag, and the terminate of an unmanaged instance                                                                                                                                                                                                                                                                                                                        |
  | `reaper`              | AWC-AREQ5 L3   | `[cloud.aws.reaper] function-name` names an `Active` Lambda function in the first allowed region, and an `ENABLED` EventBridge rule targets it with a `rate(...)` schedule of at most `reaper.period` (a `cron(...)` schedule is not evaluated and fails)                                                                                                                                                                                         |
  | `budget`              | AWC-AREQ5 L4   | `[cloud.aws.budget] name` is a monthly budget in `budget.currency` whose limit is at most `budget.cap`, with an automatic `APPLY_IAM_POLICY` action at or below 100 percent (or the limit) on the provisioner role                                                                                                                                                                                                                                |
  | `limits`              | AWC-AREQ5 L5   | The account's `ah:managed` instances and their vCPUs, counted as a launch counts them (`AwsEc2Orchestrator::limit_usage`), are within `limits.instances` and `limits.vcpus`; the details report both counts and EC2's running on-demand standard vCPU quota (`L-1216C47A`)                                                                                                                                                                        |
  | `allowlists`          | AWC-AREQ5 L5   | The simulator denies a tagged launch in each of a fixed list of regions outside `[cloud.aws.limits] regions`, and of each of a fixed list of large instance types outside `instance-types`                                                                                                                                                                                                                                                        |
  | `network`             | `network.mode` | The configured subnet (`DescribeSubnets`), else the region's default VPC (`DescribeVpcs isDefault=true`), exists; the details name the ingress and any given security groups                                                                                                                                                                                                                                                                      |
  | `managed-images`      | AWC-AREQ5 L1   | It lists the account's `ah:managed` images and snapshots (`Owner=self`) in every region of `[cloud.aws.limits] regions` with the audit's listing (`AwsEc2Orchestrator::collect_managed`, "Audit and reap"), and fails when one is past its effective deadline (the tag, capped at its creation plus `limits.max_deadline`) plus `reaper.period` plus `reaper.grace`, or has neither a deadline nor a creation time                                |
  | `canary`              | AWC-AREQ6      | With `--canary` only (below)                                                                                                                                                                                                                                                                                                                                                                                                                      |

  With no provisioner role to simulate (`legacy-ambient`, or `profile`/`ambient` without a role), the three
  simulator checks and the boundary are `not-applicable` and say why; the credential check fails. A role that
  cannot be read fails them.

- **The simulator's requests** are a data file, `crates/ah-cloud-vm/src/aws_doctor_probes.json`: for each, the
  action, the resource, the context keys (`aws:RequestTag/<prefix>…`, `aws:TagKeys`, `aws:ResourceTag/…`,
  `aws:RequestedRegion`, `ec2:InstanceType`, `iam:PassedToService`) and the required decision (`allowed`, or
  `denied`: `explicitDeny` or `implicitDeny`). Each is one `SimulatePrincipalPolicy` with the provisioner role as
  `PolicySourceArn`, which evaluates the role's policies and its permission boundary
  ([API reference](https://docs.aws.amazon.com/IAM/latest/APIReference/API_SimulatePrincipalPolicy.html)).
  The same file is evaluated, independently of the doctor, against the reference module's rendered policies by
  principalmapper's local evaluator (`crates/ah-cloud-vm/tests/aws_doctor_reference_policies.py`), so the list
  and the reference policies cannot drift apart.
- **The bound** (AWC-AREQ5): `reaper.period` plus `reaper.grace` past each deadline, so no managed resource
  exists longer than `limits.max_deadline` plus those two; at most `limits.instances` instances and
  `limits.vcpus` vCPUs; spend bounded by `budget.cap` a month. Printed with every report.
- **Live or recorded.** Every check lists the endpoints it reached and whether each was an override; its
  `evidence.mode` is `local` (configuration only), `live` (only AWS's own endpoints) or `recorded` (at least one
  override: a recording, a stand-in or a mock). The report's `live` is `true` only when no check is `recorded`,
  and the text report says plainly when it is not. A doctor run against recordings, as every test is, proves the
  doctor's logic and nothing about an account, and it never admits a real launch (below).
- **The report** (`--json`, and the stored result): `{"version": 1, "checked_at", "passed", "live", "account",
"provisioner_role", "credential_source", "config_fingerprint", "bound": {"beyond_deadline_minutes",
"max_deadline_minutes", "max_lifetime_minutes", "max_instances", "max_vcpus", "budget_cap"}, "checks": [{"id",
"requirement", "verdict": "pass" | "fail" | "not-applicable", "summary", "details", "remedy", "evidence":
{"mode", "endpoints"}}]}`. `passed` is no check failed. Exit status 0 when passed, 1 when a check failed, 5
  when the doctor could not run, and 14 when it could not store its result ([CLI/cloud-aws.md](CLI/cloud-aws.md)).
- **The canary** (`--canary`), run only when every other check passed: a launch through the adapter in a run of
  its own (`doctor-canary-<id>`) of the first type of `[cloud.aws.limits] instance-types` (the smallest by the
  contract's defaults) on the plain base image, with a deadline 15 minutes after the launch and every layer of a
  contract launch (the tags, terminate-on-shutdown, the guest's dead-man), so no single layer ever stands between
  a real resource and a leak (the manager's decision of 2026-12-05). Once EC2 reports the instance with its
  deadline tag, the doctor tears the run down itself (the ledger's `teardown_run`) and verifies by the run tag
  that nothing remains (`verify_run_teardown`); it passes when both hold and fails, naming what remains,
  otherwise. Were the doctor to stop mid-way, the dead-man and the reaper remove the instance at its deadline. The
  canary does not prove the reaper: its presence and schedule are the `reaper` check's, and the deliberate proof
  that it removes an abandoned run on a real account is the proof run's (AWP6). The canary's launch is the
  doctor's own and is not gated.
- **The launch gate.** The doctor stores its report as `<state>/cloud/aws/doctor/last-result.json` (directory
  `0700`, file `0600`, replaced atomically). Every real launch, one to AWS's own EC2 endpoint (no
  `AWS_EC2_ENDPOINT`), whatever its credential source, the legacy chain included, reads it first, before any AWS
  call (the adapter's `RunInstances` path and the plain base launch check it first, and the operations worker
  checks it before the session image lookup), and is refused, with a diagnostic naming each reason and its name
  and telling the operator to run `ah cloud aws doctor` and fix what it reports (a daemon launch takes no override),
  when: there is no result (`missing`) or it cannot be read (`unreadable`); it is older than `doctor.max_age`
  (`[cloud.aws.doctor] max-age-days`, default 7) or dated in the future (`stale`); a check failed (the check's
  id, e.g. `credential-source`, so a `legacy-ambient` host is refused); it was taken for another `[cloud.aws]`
  configuration (`config-changed`, by the SHA-256 of the table's JSON); or it is not `live` (`recorded`). Only the
  last result counts: a failed run after a passing one refuses.
- **The override.** `ah agent start --aws-doctor-override <name>[,<name>…]` admits one launch when its names
  cover every reason the gate gives. It is used up by that launch (a second launch of the same command is refused
  again), appended to `<state>/cloud/aws/doctor/overrides.jsonl` (`{"v": 1, "at", "run", "overridden",
"blocks": [{"name", "reason"}]}`) before the launch goes on, and logged as a warning; an override that cannot be
  recorded admits nothing. The daemon's launches (REST, operations worker) take no override today: on such a host
  the operator runs the doctor.
- **Not yet proven against an account.** The doctor's tests answer the simulator from recordings copied from the
  API reference's documented response shape and check the reference policies with a local evaluator; the canary
  is tested against the recording EC2 only, and the reaper's removal of an expired orphan only with a stand-in. The real simulator and a canary on a real account are AWP6's entry
  criteria.

## Audit and reap

AWP3 recorded these details while it implemented `ah cloud aws audit` and `ah cloud aws reap` (AWC-AREQ5
"Audit", AWC-AREQ7; `crates/ah-cloud-vm/src/aws_audit.rs`, the command line in
[CLI/cloud-aws.md](CLI/cloud-aws.md)). They refine those requirements and change none. Where the reference
reaper (L3, "Reference module decisions" below) had already decided a rule, the commands follow it, so the CLI
and the account's reaper agree on what is expired and in what order it goes.

- **What is listed.** Every resource tagged `<tags.prefix>managed=true`, of every kind L1 lists (instances that
  are not terminated, addresses, images and snapshots with `Owner=self`, volumes, network interfaces, security
  groups, key pairs), in every region of `[cloud.aws.limits] regions`; other regions are never described or
  touched. The describe calls filter by the tag (`tag:<prefix>managed=true`, and `tag:<prefix>run=<run>` for
  `reap --run`), follow every page (`NextToken`), and every answer is checked against the same tags again, so
  an endpoint that ignored the filter cannot make the reaper touch an unmanaged resource. A describe that fails
  fails its region: nothing in it is listed or deleted, and the region is reported.
- **When a resource is expired.** Its effective deadline is its `deadline` tag (any valid RFC 3339 form),
  capped at its creation time plus `limits.max_deadline` when its kind reports a creation time (an instance's
  first launch: the earliest of `launchTime` and its interfaces' and volumes' attachment times; a volume's or
  key pair's `createTime`, a snapshot's `startTime`, an image's `creationDate`). A missing or invalid tag falls
  back to that cap; with neither the resource is **unreapable** and reported, never guessed at. It is
  **expired** when the current time is at or past its effective deadline plus the grace (the contract's
  `reaper.grace`, 5 minutes by default, the commands' `--grace`; no `[cloud.aws]` key sets it yet), and **within the grace** between the two.
- **What `reap` deletes.** `--all-expired`: every expired resource, of every run. `--run <id>`: every managed
  resource of that run whatever its deadline, because it is L1's retry and a session's teardown removes its run
  before the deadline too; the operator names the run, and a run still in use is the operator's to choose not
  to name (confirmed by the manager 2026-12-05). Before its first delete in a region the reap prints what it
  will delete there, each resource with its expiry and effective deadline, and each outcome in its report
  carries both, so a delete before the deadline is visible. A managed resource with no `run` tag is reported as unreapable by `ah` (no session can be narrowed
  to it) and left to the account's reaper.
- **How it deletes.** Each delete is made through a session narrowed to the resource's own run (the launch's
  session policy, "The minted session"), so a reap can do nothing a launch of that run could not; on the
  legacy chain the chain's own credentials are used. The order is the reference reaper's: instances are
  terminated and waited for (at most 5 minutes by default, `--termination-wait`), then addresses
  (disassociated, then released), images (deregistered) before the snapshots that back them, volumes,
  network interfaces, security groups and key pairs. A delete EC2 refuses because a dependency still holds the
  resource (`DependencyViolation`, `VolumeInUse`, `InvalidSnapshot.InUse` and the like, or an instance already
  shutting down) is **deferred**, not failed: the next reap retries it. A `*.NotFound` answer is **gone**.
- **The ledger.** `audit` reads every run ledger in the ledger directory and reports each entry still open with
  whether the account holds it (`exists`; unknown for a region it did not describe), and marks each listed
  resource `open` or `closed` when a ledger names it. `reap` closes each resource it deleted, or found gone, in
  its run's ledger with the layer `reap` (an instance closes the volumes and interfaces created with it, as in
  the teardown), and records a deferred or failed delete there as `teardown-failed`; a resource the ledger does
  not hold (an image's snapshots, anything another host launched) is not added to it. The run's per-run
  security group, recorded by its create call, is among the resources reaped and closed this way.
- **Images and snapshots.** The images and snapshots `CreateImage` makes carry the contract's tags from their
  creation, so `audit` lists and `reap` deletes them by tag like every other kind, whether or not a ledger
  records them (images are recorded, snapshots are not). This closes the "Known gap: images and snapshots are
  outside the ledger" below for these two commands; the doctor's `managed-images` check uses the same listing
  and expiry rule ("The doctor").
- **Who removed it.** The reap logs each removal with the layer `reap`, and its JSON report names it
  (`"layer": "reap"`), so `ah` reports which layer removed a resource (AWC-AREQ7).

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
- **Known gap: images and snapshots are outside the ledger** (_the manager,
  2026-12-05_). The images and snapshots `CreateImage` makes carry the
  contract's tags from their creation (AWP2), but the per-run ledger records
  only the image (the `CreateImage` response does not name its snapshots,
  "The ledger"), and teardown deregisters the image but deletes none of its
  snapshots; teardown verification reports them as remaining. Until the
  reaper and the doctor list and handle `ah:managed` AMIs and snapshots
  (AWP3), the snapshots of an image a run made outlive the run's teardown
  and rest on the reaper's deadline alone. Closing it is an
  entry criterion of the proof run (AWP6). _Handled since AWP3_: `ah cloud aws
audit` lists them and `ah cloud aws reap` deletes them by tag, images before
  their snapshots ("Audit and reap"), and the doctor's `managed-images` check,
  which uses the audit's listing and expiry rule, fails on one past the bound
  ("The doctor").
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
