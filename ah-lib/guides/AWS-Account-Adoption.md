# AWS Account Adoption

<!-- cspell:words rolesanywhere -->

This guide is for the operator of a team that wants Agent Harbor to launch
session VMs on its own AWS account. It covers how to read the account
contract, set the account up, choose the parameters, run
`ah cloud aws doctor`, inspect and clean up afterwards, and what is not yet
proven.

The specs are authoritative and this guide does not repeat their tables:

- [Cloud-VM-AWS-Account-Contract.md](../../specs/Cloud-VM-AWS-Account-Contract.md):
  the contract (AWC-AREQ1 to AWC-AREQ10), its parameters, the doctor, audit
  and reap rules, and the known gaps.
- [CLI/cloud-aws.md](../../specs/CLI/cloud-aws.md): `ah cloud aws doctor`,
  `audit` and `reap`, their JSON documents and exit codes.
- [Configuration.md](../../specs/Configuration.md): the `[cloud.aws.*]`
  keys and their defaults.
- [Cloud-VM-Adapters.md](../../specs/Cloud-VM-Adapters.md) § Credentials and
  [Vault-Account-Credentials.md](../../specs/Vault-Account-Credentials.md)
  § Cloud provisioner credentials: how the adapter obtains AWS access.

## 1. Reading the contract

Agent Harbor launches EC2 instances with no person logged in, and promises
that nothing it created keeps costing money after the session. It can keep
that promise only on an account set up in a known way. The contract states
that setup. `ah` depends on what the contract states and the doctor can
verify, never on Terraform, account layout, or role and resource names
(AWC-AREQ1).

### The layers

The deadline tag (`ah:deadline`) is the single source of truth. Every
cleanup layer reads it, and each layer works without the others
(AWC-AREQ5):

| Layer                       | What it does                                                                                                                          | Who provides it                                               |
| :-------------------------- | :------------------------------------------------------------------------------------------------------------------------------------ | :------------------------------------------------------------ |
| Tags (AWC-AREQ4)            | `ah:managed`, `ah:run`, `ah:session`, `ah:deadline`, `ah:owner`, set in the create call itself                                        | `ah` sets them; the account's policy requires them            |
| L1, teardown and the ledger | The session's end deletes everything its run created and proves it by describing the run tag; a local per-run ledger records every id | `ah`                                                          |
| L2, the guest's dead-man    | `InstanceInitiatedShutdownBehavior=terminate` plus a power-off at the deadline from user data; volumes `DeleteOnTermination`          | `ah`, at launch                                               |
| L3, the account reaper      | A scheduled function deletes `ah:managed` resources past their deadline, without `ah`, the vault or any person                        | The account                                                   |
| L4, the budget guard        | A monthly budget alerts at 80 percent and, at 100 percent, attaches a deny-create policy to the provisioner                           | The account                                                   |
| L5, limits                  | Region, instance-type and volume allowlists, instance and vCPU counts, the longest deadline                                           | `ah` first; the account's permission boundary as the backstop |

The doctor prints the resulting **bound**: no managed resource outlives its
deadline (at most `limits.max_deadline` after creation) by more than
`reaper.period` plus `reaper.grace`, at most `limits.instances` instances and
`limits.vcpus` vCPUs exist at once, and spend stays under `budget.cap` a month.

### Requirements the operator acts on

- **AWC-AREQ2, credentials.** Launches mint a short-lived STS session,
  narrowed by a session policy to the run's tag, from one credential source.
  The long-lived secret lives only in the vault.
- **AWC-AREQ3, roles.** Roles are defined by capability: provisioner,
  optional guest instance profile, reaper and budget action. The contract's
  table lists what each must and must not do. A permission boundary (or a
  service control policy) caps the provisioner.
- **AWC-AREQ4 and AWC-AREQ5.** The account's policies require the tags at
  creation, and the account runs the reaper (L3), the budget (L4) and the
  boundary (L5).
- **AWC-AREQ6.** `ah` refuses a real launch until the doctor has passed
  recently on the current configuration.
- **AWC-AREQ9.** No secret in Terraform state, ever.

`ah` enforces the tags, the deadline cap, the allowlists, the volume limit,
the instance and vCPU counts, teardown and the dead-man. The account must
provide the provisioner role and its boundary, the tag-requiring policies,
the reaper, the budget and its action, and (in a dedicated account) the limit
alarms.

## 2. Setting up the account

### With the reference Terraform module

[`contrib/terraform/aws-session-provisioning`](../../contrib/terraform/aws-session-provisioning/README.md)
meets the contract. Apply it as an account administrator through your own
Terraform workflow. Its README lists what it creates, its variables (which
mirror the contract's parameters) and its outputs. The `ah_config` output
carries the values to copy into your `[cloud.aws.*]` configuration; its field
names are Terraform's (`max_deadline_minutes`), so translate them to the keys
in [Configuration.md](../../specs/Configuration.md) (`max-deadline`).

The module creates no credential. Mint it afterwards with the module's
`scripts/mint-credential.sh` (`static-key` or `roles-anywhere`), which stores
it in the vault, so the secret never enters Terraform state.

The reaper runs in the provider's region (the module's home region). The
doctor looks for the reaper in the first region of
`[cloud.aws.limits] regions`, so list the home region first.

### By hand, or with your own tooling

Any implementation passes if the doctor passes: CloudFormation, the console,
or an existing landing zone (AWC-AREQ1). The module README's "Adapting it, or
writing your own" lists what must hold, and `policies.tf` is the reference
policy text. Check your policies with the IAM policy simulator before you
rely on them.

### Choosing a credential source

The contract allows five sources (`credential.source`; the contract's
"Credential details" section has the exchanges):

| Source             | Use it for                                                                                            |
| :----------------- | :---------------------------------------------------------------------------------------------------- |
| `vault-static-key` | The recommended default: an IAM user that can only assume the provisioner role and rotate its own key |
| `roles-anywhere`   | No AWS secret key at all: an X.509 certificate and key in the vault, through an entry role            |
| `profile`          | A person at a terminal, development and one-time setup; never unattended                              |
| `web-identity`     | CI with a federated OIDC identity                                                                     |
| `ambient`          | A host that already has an instance or task role                                                      |

The static key and Roles Anywhere are the sources the reference
implementation supports end to end. Store either credential with
`ah credentials push --kind aws-provisioner --account <label> --from-stdin`
(what the minting script calls) or interactively with
`ah credentials aws add <name>`. `ah credentials aws show <name>` prints its
metadata, never the secret. `ah` rotates the static key itself when it is
older than `credential.rotate_after_days` (30 days by default; `0` turns this
off), and `ah credentials aws rotate <name>` rotates it by hand. A Roles
Anywhere credential is renewed by issuing a new certificate and adding it
again.

With Roles Anywhere, set `[cloud.aws.credential.roles-anywhere] role-arn` to
the entry role, whose only permission is assuming the provisioner role. An
entry role equal to the provisioner role is refused. `profile` and `ambient`
need `[cloud.aws.credential] role-arn` to get a narrowed, named session; the
doctor fails them without it.

The `[cloud.aws.credential]` table lives in the host's own configuration
(system or user layer), never a workspace's. With no table, `ah` uses the
vault's `aws-provisioner` credential when the vault holds one. With several,
set `vault-name` to pick one; a launch without it is refused and the error
names them all.

### Why ambient credentials fail the doctor

With no `[cloud.aws.credential]` table and no `aws-provisioner` credential in
the vault, the adapter falls back to the legacy chain (environment, shared
files, instance role) and logs it as
`legacy-ambient (not contract-conformant)`. That chain mints no session, is
not narrowed to the run, and tags nothing with the contract's tags, so a
stolen token could touch other runs and the cleanup layers have nothing to go
on. The doctor's `credential-source` check fails it, and its remedy names the
fix: add the vault credential or a `[cloud.aws.credential]` table. The
explicit legacy sources (`env`, `file`, `imds`, `auto`) fail the same way.

## 3. Choosing parameters

The keys live in the host's own configuration, for example
`~/.config/agent-harbor/config.toml` on Linux; a workspace cannot set them,
because they decide what a launch may spend. An unknown or malformed key fails
the adapter's construction and names the key. The values below are the
defaults the specs state:

```toml
[cloud.aws.limits]
regions = ["us-east-1"]
instance-types = ["t3.small", "t3.medium"]
instances = 4
vcpus = 8
volume-gib = 100
max-deadline = "4h"

[cloud.aws.network]
ingress = [] # none: the per-run security group admits nothing

[cloud.aws.reaper]
function-name = "<your reaper Lambda>" # required by the doctor
period-minutes = 10
grace-minutes = 5

[cloud.aws.budget]
name = "<your budget>" # required by the doctor
cap = 50 # no default: your monthly cap
currency = "USD"

[cloud.aws.boundary]
arn = "<the provisioner's boundary ARN>" # unset: any boundary passes
scp = false

[cloud.aws.doctor]
max-age-days = 7
```

| Key                                      | Default                     | Rationale, and when to change it                                                                                                                                                            |
| :--------------------------------------- | :-------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `limits.regions`                         | `["us-east-1"]`             | Launches, `audit` and `reap` touch only these regions. Add a region before launching there; keep the reaper's region first                                                                  |
| `limits.instance-types`                  | `["t3.small", "t3.medium"]` | Deliberately small. A launch sized by CPU count (`m5.xlarge`) is refused, never downsized. Add the types you need; the first type is the doctor's canary                                    |
| `limits.instances`, `limits.vcpus`       | 4, 8                        | Concurrent maximum across every host using the account, counted from the account. Raise both when sessions queue on them                                                                    |
| `limits.volume-gib`                      | 100                         | Largest root volume a launch may configure or request; suits the default types. Raise it for compute-heavy hosts that build large trees, and raise the boundary's volume condition to match |
| `limits.max-deadline`                    | 4 hours                     | Longest session deadline; a longer session lifetime is clamped to it and a launch naming none gets it. Raise it only for sessions that run longer, since it lengthens the worst-case leak   |
| `network.ingress`                        | none                        | CIDRs the per-run security group admits on TCP 22. Needed only for plain-base-image launches, which `ah` reaches over SSH; `ah` never guesses your address and refuses a `/0` prefix        |
| `reaper.period-minutes`                  | 10                          | Must be at least the reaper's `rate(...)` schedule. A shorter period tightens the bound but runs the function more often                                                                    |
| `reaper.grace-minutes`                   | 5                           | Slack past a deadline before the doctor counts an image or snapshot as leaked, and part of the printed bound                                                                                |
| `budget.name`, `budget.cap`, `.currency` | unset, unset, `USD`         | The doctor checks that the named budget's limit is at most `cap`. Set the cap to what you accept losing in a month if every other layer failed                                              |
| `boundary.arn`, `boundary.scp`           | unset, `false`              | Name the boundary so the doctor checks that exact one. Set `scp = true` when a service control policy caps the provisioner instead                                                          |
| `doctor.max-age-days`                    | 7                           | How old the last passing doctor result may be. Lower it for an account whose policies others change often                                                                                   |

The credential keys (`source`, `vault-name`, `session-seconds` 900 to 3600,
default 3600; `rotate-after-days`, default 30; `role-arn`, `profile`,
`region`; the `roles-anywhere` and `web-identity` tables) are in the
contract's "Parameters" and "Credential details" sections.

Every change to the `[cloud.aws]` configuration invalidates the stored doctor
result (`config-changed`): run the doctor again after editing it.

## 4. Running the doctor

```sh
ah cloud aws doctor            # read-only checks
ah cloud aws doctor --json     # the same report as JSON
ah cloud aws doctor --canary   # also launches and tears down one real instance
```

### What it checks

One check per requirement, each `pass`, `fail` or `not-applicable` with a
summary, details and, on failure, a remedy: `credential-source`,
`role-capabilities`, `permission-boundary`, `tag-enforcement`, `reaper`,
`budget`, `limits`, `allowlists`, `network`, `managed-images` and `canary`.
The contract's "The doctor" section has the pass condition of each. The role,
tag and allowlist checks ask the IAM policy simulator, never read policy text.

### Two identities

The provisioner may do nothing in IAM, so it cannot read the reaper, the
budget or its own role. The doctor therefore runs as two identities, and each
check's `as:` line names which:

- **provisioner**: the host's configured credential source, which mints a
  session as a launch would and makes the EC2 reads and the canary;
- **operator**: your own identity from the default AWS chain (environment,
  shared profile or SSO), which makes read-only IAM, STS, Lambda,
  EventBridge, Budgets and Service Quotas calls.

So run the doctor from a shell where your own AWS identity can read IAM and
the account's reaper and budget.

### Live or recorded

Each check records the endpoints it reached. A check is `live` when it used
only AWS's own endpoints and `recorded` when any endpoint was overridden (the
`AWS_ENDPOINT_URL_*` or `AWS_EC2_ENDPOINT` variables). A report with any
recorded check says so at the top and never admits a real launch. Unset the
override variables before the run that is meant to open the gate.

### The canary

`--canary` runs only when every other check passed. It launches a real,
billed EC2 instance: the first type of `[cloud.aws.limits] instance-types`
on the plain base image, with a 15-minute deadline and every layer of a
contract launch, the guest's dead-man included. The doctor then tears the
run down itself and verifies by the run tag that nothing remains. If the
doctor stops part-way, the dead-man and the reaper remove the instance at its
deadline. The canary costs money (cents at the default types), so run it
deliberately: after setting up the account and after changing its policies,
not on a schedule. The canary does not prove the reaper deletes an abandoned
run; the `reaper` check covers only its presence and schedule.

### Exit codes and the stored result

| Code | Meaning                                                            |
| :--- | :----------------------------------------------------------------- |
| 0    | Every check passed and the result was stored                       |
| 1    | A check failed (`aws_doctor_failed`)                               |
| 5    | The doctor could not run: configuration or credential source       |
| 14   | The report printed but the result could not be stored for the gate |

The result is stored in `<state>/cloud/aws/doctor/last-result.json`.

### The launch gate

Every launch to AWS's own EC2 endpoint reads the stored result first, before
any AWS call, and is refused for each of these reasons:

- `missing` or `unreadable`: no usable result;
- `stale`: older than `doctor.max-age-days`, or dated in the future;
- a failed check's id, such as `credential-source`;
- `config-changed`: the `[cloud.aws]` configuration differs from the one
  checked;
- `recorded`: the result is not live.

Only the last result counts: a failed run after a passing one refuses.

The override is CLI-only. To launch once past the gate with `ah agent
start`, name every reason:

```sh
ah agent start --vm-orchestrator aws-ec2 --aws-doctor-override stale,credential-source ...
```

The override admits that command's one launch, is appended to
`<state>/cloud/aws/doctor/overrides.jsonl` and logged as a warning. Launches
through the daemon (REST and the operations worker) take no override: on such
a host, run the doctor and fix what it reports.

## 5. Day-two operations

### Audit

```sh
ah cloud aws audit [--grace <DURATION>] [--json]
```

Read-only. It lists every `ah:managed` resource in every allowed region,
marked `live`, `within-grace`, `expired` or `unreapable`, and every local run
ledger entry still open with whether the account still holds it. Run it after
an interrupted session, and whenever a cost report surprises you.

### Reap

```sh
ah cloud aws reap --all-expired [--grace <DURATION>] [--termination-wait <DURATION>] [--json]
ah cloud aws reap --run <RUN> [--termination-wait <DURATION>] [--json]
```

- `--all-expired` deletes every resource past its effective deadline plus
  the grace, of every run. It is the account reaper's rule, run by hand.
- `--run <RUN>` deletes every resource of one run **whatever its deadline**:
  the session teardown retried. Name only a run that has ended. Before the
  first delete in each region it prints its plan to stderr, each resource with
  its expiry and deadline.
- `--grace` defaults to `5m` (seconds, or `<n>s`, `<n>m`, `<n>h`; `0` for
  none). `--termination-wait` defaults to `5m`.

Each delete runs through a session narrowed to the resource's own run. A
delete blocked by a dependency is `deferred`: run the reap again. A resource
with no run tag is left to the account's reaper.

| Code | Meaning                                                                           |
| :--- | :-------------------------------------------------------------------------------- |
| 0    | Every region and ledger read and no delete failed (deferred deletes do not count) |
| 14   | The report printed, but a region or ledger could not be read, or a delete failed  |
| 5    | Nothing could start: configuration or credential source                           |
| 2    | Usage: for `reap`, neither or both of `--run` and `--all-expired`                 |

## 6. Known limits

- **Not yet proven against a real account.** Three things have not run
  against AWS yet:
  - the doctor's simulator checks, which have run only against recorded
    answers and a local evaluator of the reference policies, never the real
    IAM policy simulator;
  - a live `--canary`, which has run only against a recording EC2;
  - the reaper's removal of an abandoned run on a real account, shown only
    against a stand-in.

  All three belong to the proof run (AWP6 in
  [the milestones](../../milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org)),
  which is still pending. Treat your first real run as that proof: watch it
  and the bill.

- **An image's snapshots outlive the session's teardown.** The run ledger
  records an image a session makes, and teardown deregisters it, but not the
  snapshots behind it, which `CreateImage` does not name. They carry the
  run's tags, so `ah cloud aws reap` and the account's reaper delete them,
  and `audit` and the doctor's `managed-images` check list them.
- **A `cron(...)` reaper schedule fails the doctor.** The `reaper` check
  evaluates only `rate(...)` schedules. Use `rate(...)`, as the reference
  module does.
- **No configuration key for the audit and reap grace.** `--grace` is the
  only way to set it for `audit` and `reap`; they do not read
  `[cloud.aws.reaper] grace-minutes`, which only the doctor uses.
- **A launch that names no volume size is not checked.** It keeps the image's
  own root volume, which `ah` cannot size before resolving the image; the
  permission boundary's volume condition is the only bound for it.
- **Limit alarms in a shared account.** The module's vCPU and instance-count
  alarms count the whole home region, so in an account with other workloads
  they are in alarm from the start and carry no signal; the counts then rest
  on `ah` and the doctor
  ([issue](../../issues/2026-11-26-the-aws-modules-limit-alarms-count-the-whole-region-so-they-are-always-in-alarm-in-a-shared-account.org)).
- **Concurrent launches can pass one count.** Two launches racing past the
  instance and vCPU count can both proceed; the account's alarms are the
  backstop.
- **The daemon cannot override the gate.** REST and operations-worker
  launches need a passing doctor result.
- **The legacy chain is outside the contract.** It tags nothing, keeps no
  ledger and checks no limit; only the gate stops it.
