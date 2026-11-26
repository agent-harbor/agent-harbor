# Agent Harbor AWS session provisioning (reference Terraform module)

<!-- cspell:words rolesanywhere principalmapper -->

This module sets up an AWS account so Agent Harbor can launch session VMs on
EC2 with no person logging in, and so nothing it creates keeps costing money
after the session. It is the reference implementation of the
[Cloud VM AWS Account Contract](../../../specs/Cloud-VM-AWS-Account-Contract.md)
(AWC-AREQ1 to AWC-AREQ10). `ah` depends only on the contract, not on this
module. A team can apply the module as it is, adapt it, or meet the contract
some other way, and `ah cloud aws doctor` checks the account either way.

## What it creates

| Part                                    | Resources                                                                                                                                                         | Contract             |
| --------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------- |
| Provisioner (the role `ah` assumes)     | `aws_iam_role.provisioner`, its inline policy `sessions`                                                                                                          | AWC-AREQ3, AWC-AREQ4 |
| Permission boundary                     | `aws_iam_policy.boundary` (or `boundary.arn`)                                                                                                                     | AWC-AREQ3, L5        |
| The key's IAM user (`vault-static-key`) | `aws_iam_user.provisioner`, its policy and boundary. **No access key**                                                                                            | AWC-AREQ2, AWC-AREQ9 |
| Roles Anywhere (`roles-anywhere`)       | `aws_rolesanywhere_trust_anchor`, `aws_rolesanywhere_profile`                                                                                                     | AWC-AREQ2            |
| Guest instance profile (optional)       | `aws_iam_role.guest`, its boundary, `aws_iam_instance_profile.guest`                                                                                              | AWC-AREQ3            |
| Reaper                                  | `aws_lambda_function.reaper` (code: `reaper/ah_reaper`), `aws_iam_role.reaper` and its boundary, `aws_cloudwatch_event_rule.reaper` (schedule), log group, alarms | AWC-AREQ5 L3         |
| Budget guard                            | `aws_budgets_budget.sessions` (alert), `aws_budgets_budget_action.deny_create`, `aws_iam_policy.deny_create`, `aws_iam_role.budget_action` and its boundary       | AWC-AREQ5 L4         |
| Alarms                                  | `aws_sns_topic.alarms` (and email subscriptions), reaper failures, deletions, not running, vCPU and instance counts                                               | AWC-AREQ5 L3, L5     |
| Network                                 | nothing (`default-vpc`, `given`), or a VPC with public subnets (`managed`)                                                                                        | `network.mode`       |

The default configuration creates 29 resources. `tests/test_module_plans.py`
checks the plan against this list.

Every role and user the module creates has a permissions boundary: the
provisioner's is the contract's cap, and the reaper, the budget-action role
and the key's user are each capped at their own policy, so a policy attached
later cannot widen them. A team that delegates IAM to a deployment role can
therefore require a boundary on every role that role creates
(`iam:PermissionsBoundary`), and this module meets it.

## Applying it with Terraform

Run as an administrator of the account (an IAM Identity Center profile, say):

```hcl
module "agent_harbor_sessions" {
  source = "<path or git URL of agent-harbor>//contrib/terraform/aws-session-provisioning"

  regions        = ["us-east-1"]
  instance_types = ["t3.small", "t3.medium"]
  budget = {
    cap          = 50
    alert_emails = ["ops@example.com"]
  }
  alarm_emails = ["ops@example.com"]
}

output "agent_harbor" {
  value = module.agent_harbor_sessions.ah_config
}
```

```sh
export AWS_PROFILE=<admin profile>
terraform init
terraform plan -out plan.out    # review: every policy is readable in the plan
terraform apply plan.out
```

The provider's region is the home region. The reaper, its alarms and the
`managed` network live there, and the reaper sweeps every region in
`regions`. Then mint the long-lived credential into the vault. That step is
outside Terraform, so the secret never enters the state:

```sh
contrib/terraform/aws-session-provisioning/scripts/mint-credential.sh static-key \
  --user "$(terraform output -raw provisioner_user_name)" \
  --role-arn "$(terraform output -raw provisioner_role_arn)" \
  --label <vault account name>
```

For Roles Anywhere, use `mint-credential.sh roles-anywhere` with the trust
anchor and profile ARNs from the `roles_anywhere` output. Pass
`--acm-pca-arn` when an ACM private CA signs the certificates, or
`--sign-command '<cmd>'` for your own CA (the command reads the CSR on stdin
and prints the certificate). The script refuses to create a key for a user
that already has one, because rotation is done by `ah`. It also refuses while
the AWS CLI's `cli_history` is on, since the history would store the
response. If the vault refuses the key, the script deletes the key again.

Finally, point `ah` at the outputs (`ah_config`) and run `ah cloud aws doctor`.

### Variables (the contract's parameters)

| Variable                                                                       | Parameter                       | Default                                     |
| ------------------------------------------------------------------------------ | ------------------------------- | ------------------------------------------- |
| `regions`                                                                      | `regions`                       | `["us-east-1"]`                             |
| `network.mode`, `.vpc_id`, `.subnet_ids`, `.security_group_ids`, `.cidr_block` | `network.mode`                  | `default-vpc`                               |
| `network.ingress_cidrs`                                                        | `network.ingress`               | empty: the operator's address, set by `ah`  |
| `instance_types`                                                               | `instance_types`                | `["t3.small", "t3.medium"]`                 |
| `limits.instances`, `.vcpus`, `.max_deadline_minutes`, `.volume_gib`           | `limits.*`                      | 4, 8, 240, 100                              |
| `ami_owners`                                                                   | `ami.owners`                    | this account and Canonical (`099720109477`) |
| `tags.prefix`, `tags.extra`                                                    | `tags.prefix`, `tags.extra`     | `ah:`, none                                 |
| `credential.sources`                                                           | `credential.source`             | `["vault-static-key"]`                      |
| `credential.session_seconds`                                                   | `credential.session_seconds`    | 3600                                        |
| `reaper.period_minutes`, `reaper.grace_minutes`                                | `reaper.period`, `reaper.grace` | 10, 5                                       |
| `budget.cap`, `budget.currency`                                                | `budget.cap`, `budget.currency` | required, `USD`                             |
| `boundary.arn`                                                                 | `boundary.arn`                  | the module's boundary                       |
| `doctor_max_age_days`                                                          | `doctor.max_age`                | 7                                           |

There are also operational variables: `name_prefix`, `iam_path`,
`resource_tags`, `guest`, `alarm_emails`,
`credential.allow_key_self_rotation` (`true`; set `false` for a team that
rotates the key by hand), `budget.alert_percent` (80),
`budget.action_percent` (100), `budget.scope`, `reaper.dry_run`,
`reaper.log_retention_days` and `reaper.max_wait_seconds`. None of them is a
secret, and no secret can be passed in (AWC-AREQ9).

### Outputs

Every output is safe to print: role and policy ARNs, the user's name, the
Roles Anywhere ARNs, the reaper's names, the budget's name, the tag keys, the
network and `ah_config`. `bound_minutes` is the reaper period plus the grace,
the bound of AWC-AREQ5 beyond each deadline.

## How each requirement is met

| Requirement                                             | Module part                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| ------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| AWC-AREQ1 (contract, not implementation)                | Every name and ARN is derived from `name_prefix`/`iam_path` and output. `ah` reads `ah_config` and depends on nothing else                                                                                                                                                                                                                                                                                                                                                                                                             |
| AWC-AREQ2 (no login; secret only in the vault)          | The provisioner's trust policy, one statement per source in `credential.sources`. The user whose policy and boundary allow `sts:AssumeRole` on the provisioner and, with `credential.allow_key_self_rotation` (on by default), `iam:CreateAccessKey`, `iam:DeleteAccessKey`, `iam:ListAccessKeys` and `iam:UpdateAccessKey` on itself only, so that `ah` rotates the key. Roles Anywhere anchor and profile. Sessions of at most 3600 s. The key or certificate is minted by `scripts/mint-credential.sh` and never becomes a resource |
| AWC-AREQ3 (roles by capability, boundary)               | `policies.tf`: the provisioner, reaper, budget-action and guest policies, and the provisioner's boundary, which also caps any policy attached later. The provisioner has nothing in IAM except, with a guest profile, `iam:PassRole` of the guest role to `ec2.amazonaws.com` (in its policy and its boundary)                                                                                                                                                                                                                         |
| AWC-AREQ4 (tags at creation, enforced)                  | Every create requires `managed=true`, `run`, `session`, `owner` and a deadline of the fixed form in `aws:RequestTag`. `CreateTags` is allowed only with `ec2:CreateAction`. Changes need `aws:ResourceTag/<prefix>managed=true`. The contract's tags cannot be set, changed or removed after creation                                                                                                                                                                                                                                  |
| AWC-AREQ5 L3 (reaper)                                   | `reaper.tf` and `reaper/ah_reaper`: a Lambda every `reaper.period` deletes expired managed instances, addresses, images, snapshots, volumes, interfaces, security groups and key pairs in every allowed region, in dependency order. It logs a JSON report naming the layer and publishes metrics that alarm                                                                                                                                                                                                                           |
| AWC-AREQ5 L4 (budget guard)                             | `budget.tf`: monthly budget, alert at 80 %, and at 100 % an automatic action attaching `deny-create` (all creates and starts denied, teardown still allowed)                                                                                                                                                                                                                                                                                                                                                                           |
| AWC-AREQ5 L5 (limits)                                   | The boundary's region, instance-type, volume-size and image-owner caps. The longest deadline: enforced by `ah` and by the reaper, which caps every deadline at creation plus `limits.max_deadline`. The counts: enforced by `ah` and the doctor, and watched by the vCPU and instance-count alarms (below)                                                                                                                                                                                                                             |
| AWC-AREQ8 (reference module, minting outside Terraform) | This directory, and `scripts/mint-credential.sh`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| AWC-AREQ9 (no secret in state)                          | No credential resource, variable or output. `tests/test_module_plans.py` scans the plan JSON                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| AWC-AREQ10 (local first)                                | `tests/run.sh`: everything above is checked against local stand-ins, with no network but loopback                                                                                                                                                                                                                                                                                                                                                                                                                                      |

## What IAM cannot express, and where it is enforced instead

The contract's L5 (as amended, confirmed by the manager 2026-11-25) places
these two limits where they can be enforced:

- **The longest deadline.** IAM compares a condition key only with literal
  values, so no policy can deny "a deadline later than now plus
  `limits.max_deadline`". The provisioner's policy fixes the deadline's
  form, and the contract's tags cannot be changed after creation. The
  reaper treats every resource as expiring at its creation time plus
  `limits.max_deadline` at the latest. This applies to every kind EC2 reports
  a creation time for (instances, volumes, snapshots, images, key pairs); an
  instance's creation time is its first launch, which a stop and start does
  not move.
  `ah` refuses a longer deadline before it calls AWS (AWP2).
- **The number of instances and vCPUs.** Service quotas cannot be set below
  AWS's defaults. `ah` enforces `limits.instances` and `limits.vcpus`, and
  the doctor reports the account's quotas. In the account, two alarms watch
  the home region: one when running on-demand vCPUs (EC2's `AWS/Usage`
  metric) exceed `limits.vcpus`, one when running instances (a CloudWatch
  Metrics Insights count of `StatusCheckFailed`, which EC2 reports for every
  running instance each minute) exceed `limits.instances`. Both alarms count
  the home region only, and the instance count includes instances `ah` does
  not manage. The instance-type allowlist bounds each instance's vCPUs.

  **Known gap in a shared account.** If other workloads in the home region
  already exceed the limits, both alarms are in alarm from their first
  evaluation and carry no signal; the count limits then rest on `ah` and the
  doctor alone. The vCPU metric has no tag dimension, and counting only
  `ah:managed` instances would need an account-wide CloudWatch setting
  ("resource tags for telemetry") that the module does not own. See
  [the issue](../../../issues/2026-11-26-the-aws-modules-limit-alarms-count-the-whole-region-so-they-are-always-in-alarm-in-a-shared-account.org).

The [contract's "Reference module decisions"](../../../specs/Cloud-VM-AWS-Account-Contract.md#reference-module-decisions)
section records these and the module's other choices.

## Adapting it, or writing your own

Anything the contract does not fix can change: names, paths, the network,
extra statements in the guest policy, a boundary of your own (`boundary.arn`)
or a service control policy in its place, another schedule mechanism for the
reaper. What must hold is what the doctor checks:

1. A provisioner that can do the "Does" column of AWC-AREQ3 and none of the
   "Must not" column, even with more policies attached. Run your policies
   through `tests/test_module_policies.py`'s request list, or through the IAM
   policy simulator, before you apply them.
2. The tags of AWC-AREQ4, required in the create call.
3. A reaper of every kind of AWC-AREQ5 L1, independent of `ah`, the vault and
   any person. `reaper/ah_reaper` is a library (`ah_reaper.reaper.reap`), so it
   can run under another scheduler.
4. A budget whose action stops creates at the cap.
5. A credential source from AWC-AREQ2 whose long-lived material is never in
   Terraform state.

A team writing CloudFormation or using the console can read `policies.tf`
as the reference policy text. The rendered JSON is in `terraform plan`'s
output.

## Testing

```sh
just test-aws-session-provisioning-module             # everything
contrib/terraform/aws-session-provisioning/tests/run.sh policies   # one check: unit, reaper, policies, plans, mint
```

The first run builds Terraform with the AWS and archive providers, Moto and
principalmapper through Nix (`tests/tools.nix`). Each check runs in a private
network namespace in which only loopback is up, with fake credentials, so
nothing can reach AWS. The checks:

- `unit`: the reaper's decisions (`reaper/tests/test_decisions.py`).
- `reaper`: the reaper's code against Moto's EC2, for one resource of every
  kind in every class (`reaper/tests/test_reaper_against_moto.py`).
- `policies`: the policies as Terraform renders them, evaluated with
  principalmapper's local IAM evaluator (`tests/test_module_policies.py`).
- `plans`: `terraform validate` and plans of each network mode and credential
  source, a secret scan of the plan JSON, and IAM's size limits
  (`tests/test_module_plans.py`).
- `mint`: the minting script with recording stand-ins for `aws` and `ah`
  (`tests/test_mint_credential.py`).

Each test file's header says what it proves, which stand-ins it uses and why,
and how its negative control and falsifying mutation run.
