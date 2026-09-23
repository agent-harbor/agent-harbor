<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapter — AWS (EC2 + AMI) research
status: Draft, Research
milestone: CV1
last_updated: 2026-06-09

---

Research input for the [Cloud-VM-Adapters](../../specs/Cloud-VM-Adapters.md)
campaign. Scope is **AWS EC2 only**; sibling clouds are covered in
CV2–CV10. The output is intended to feed the protocol-design milestone
(CV13) and the eventual AWS implementation milestone (CV28+).

Versions referenced (newest stable as of 2026-06): `aws-cli/2.27.x`,
`boto3 1.40.x`, `aws-sdk-ec2` 1.x ([crates.io](https://crates.io/crates/aws-sdk-ec2)),
LocalStack `2026.05.0`, moto `5.2.x`.

## 1. EC2 instance lifecycle

### 1.1 `RunInstances` — the provisioning call

`RunInstances` turns a request into a running VM. The call surface is
the same JSON shape across SDKs; the AH adapter needs a small subset:

| Field                   | Required | Notes for AH                                                                                                                                                                                           |
| ----------------------- | -------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `ImageId`               | yes      | The AMI to boot. AH adapter resolves an `image_ref` (e.g. `agent-harbor-base-x86_64-2026.06`) to a region-specific AMI id via a lookup table or `DescribeImages` filter.                               |
| `InstanceType`          | yes      | AH `size_class` maps to a list, e.g. `small → t3.small`, `medium → m6i.large`, `gpu → g5.xlarge`.                                                                                                      |
| `MinCount` / `MaxCount` | yes      | Always `1`/`1` for AH (one VM per request).                                                                                                                                                            |
| `KeyName`               | no       | Optional; AH prefers to inject its own ed25519 pubkey via `user-data` and skip `KeyName` entirely so no SSH key needs to exist in EC2's key-pair store.                                                |
| `SecurityGroupIds`      | no       | Adapter creates a per-session SG (egress-all, ingress nothing) or uses a pre-created `ah-default` SG; outbound reverse-SSH from the VM to the host daemon does not need ingress rules.                 |
| `SubnetId`              | no       | Defaults to the default-VPC subnet; AH adapter should let the caller override.                                                                                                                         |
| `UserData`              | no       | Base64-encoded cloud-init / shell script that injects the host's pubkey, sets `AH_DAEMON_URL`, and starts the in-VM `ah agent` over the reverse tunnel. Up to 16 KB after base64.                      |
| `IamInstanceProfile`    | no       | Profile name or ARN. Used so the in-VM agent can pull from S3 / write CloudWatch logs without static credentials.                                                                                      |
| `TagSpecifications`     | no       | Apply tags at creation atomically: `ah:session_id`, `ah:created_by`, `ah:ttl_at` (ISO-8601), `ah:cost-center`. Tagging at `RunInstances` time avoids the orphan-tag race that `CreateTags` introduces. |
| `InstanceMarketOptions` | no       | Set `MarketType=spot` with `SpotOptions.InstanceInterruptionBehavior=terminate` for cheap ephemeral VMs.                                                                                               |
| `MetadataOptions`       | no       | **Always set `HttpTokens=required`** to force IMDSv2.                                                                                                                                                  |
| `BlockDeviceMappings`   | no       | Override root-volume size, type (`gp3` is the cost-optimal default), and `DeleteOnTermination=true` (default for root, **not** for additional volumes).                                                |

Reference: [`RunInstances` API](https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_RunInstances.html),
[`aws ec2 run-instances`](https://docs.aws.amazon.com/cli/latest/reference/ec2/run-instances.html),
[`aws_sdk_ec2::Client::run_instances`](https://docs.rs/aws-sdk-ec2/latest/aws_sdk_ec2/client/struct.Client.html#method.run_instances).

```bash
aws ec2 run-instances \
  --image-id ami-0abcd1234 \
  --instance-type t3.small \
  --metadata-options HttpTokens=required,HttpEndpoint=enabled \
  --user-data file://./user-data.sh \
  --tag-specifications 'ResourceType=instance,Tags=[{Key=ah:session_id,Value=s-42},{Key=ah:ttl_at,Value=2026-06-10T01:00Z}]' \
  --instance-market-options 'MarketType=spot' \
  --count 1
```

### 1.2 State machine and waiters

States: `pending → running → stopping → stopped → shutting-down → terminated`.
Transitions are eventually consistent — `DescribeInstances` may show
`pending` for several seconds after `RunInstances` returns success.

Two ways to wait for `running`:

- **Built-in waiter.** `aws ec2 wait instance-running --instance-ids i-…`,
  `boto3 client.get_waiter('instance_running')`,
  `aws_sdk_ec2::client::Waiters::wait_until_instance_running(...)`. Polls
  `DescribeInstances` every 15 s, up to 40 attempts (10 min) by default.
- **Manual polling.** Useful when the adapter wants to stream
  progress to the AH daemon. Poll every 2–5 s; back off after the first
  minute.

`instance-status-ok` (uses `DescribeInstanceStatus`) is a useful
follow-on: `running` only means the hypervisor has the VM up — not
that the OS booted, networking is up, or user-data ran.

### 1.3 Stop vs terminate

- **Stop**: VM keeps its root EBS volume and ENI; resumes with the same
  private IP (and same public IP only if it had an Elastic IP). You
  **stop paying for compute** but **keep paying for EBS** (~$0.08 / GB
  / month for `gp3` in `us-east-1`) and any allocated Elastic IPs.
- **Terminate**: Root EBS volume is deleted by default
  (`DeleteOnTermination=true`); ENI is freed. Free thereafter.

For AH the right default is `terminate` at session end. `stop` is a
useful "pause my long-running session overnight" affordance but creates
an orphan-billing risk if the daemon crashes — CV14's persistence layer
must track stopped instances too.

### 1.4 TTL / auto-termination

AH needs an "even if my daemon dies, this VM goes away in N hours"
guarantee. Four candidates:

1. **Spot with `InstanceInterruptionBehavior=terminate`.** Cheap, but
   AWS chooses the interruption time — useless as a TTL mechanism.
2. **Auto Scaling Group with scheduled scale-in.** Heavyweight for a
   single VM.
3. **EventBridge Scheduler + Lambda.** The adapter creates a one-shot
   schedule that invokes a Lambda calling `TerminateInstances` filtered
   by tag. Requires hosting a small Lambda in the user's account.
4. **In-VM self-destruct.** `shutdown -h +<minutes>` from user-data,
   combined with `InstanceInitiatedShutdownBehavior=terminate` on
   `RunInstances`. No extra AWS resources.

Recommendation: **(4) as the cheap default**, with EventBridge as a
fallback for hardened deployments where the user-data path can fail.

## 2. AMI build and distribution

### 2.1 Packer builders

[Packer's amazon plugin](https://developer.hashicorp.com/packer/integrations/hashicorp/amazon)
ships four builders:

- **`amazon-ebs`** — launches a source AMI, runs provisioners, snapshots
  the root EBS volume into a new AMI. **The right choice for AH's
  base image.** Fast, supports all instance types, supports HVM and ARM.
- **`amazon-ebssurrogate`** — builds a brand-new root volume from
  scratch. Use when starting from a non-Amazon-built base (e.g. an
  uploaded Debian cloud image).
- **`amazon-instance`** — instance-store-backed AMIs (S3 bundle flow).
  Effectively deprecated.
- **`amazon-import`** — uploads a local `.vmdk`/`.ova`/`.raw` and runs
  `ImportImage`. Long upload+convert step.

For AH, `amazon-ebs` from an upstream Debian/Ubuntu/AL2023 AMI with
provisioners that install `ah` and the agent runtimes is the right path.

### 2.2 `aws ec2 create-image`

A no-Packer alternative for ad-hoc snapshots:
[`CreateImage`](https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_CreateImage.html)
captures a running instance's root volume (plus any attached volumes)
into a new AMI. Useful for the AH `snapshot` op (§6); not the right
path for clean reproducible builds.

### 2.3 Sharing

- **`ModifyImageAttribute --launch-permission`** — per-account
  sharing (`UserIds=[123456789012]`) or fully public
  (`Group=all`). Public AMIs are visible in the Community AMIs tab.
- **AWS Resource Access Manager (RAM)** — share with an entire AWS
  Organization or OU. Cleaner than enumerating account ids.
- **AWS Marketplace** — paid listings, requires a Marketplace seller
  account, multi-week onboarding, and a fee per transaction. Probably
  overkill for AH's open base images; use Community AMIs.

### 2.4 Cross-region copy and KMS

`aws ec2 copy-image` creates a region-local copy. Customer-managed KMS
keys require a corresponding key in the destination region plus a
cross-region `kms:CreateGrant`. AH's published base images should use
the AWS-managed `aws/ebs` key to side-step this entirely.

## 3. IMDS v2 (Instance Metadata Service)

The Instance Metadata Service is a link-local HTTP endpoint
(`169.254.169.254`) accessible from inside the VM. IMDSv2 requires a
session token obtained via PUT:

```bash
TOKEN=$(curl -s -X PUT "http://169.254.169.254/latest/api/token" \
   -H "X-aws-ec2-metadata-token-ttl-seconds: 21600")
curl -s -H "X-aws-ec2-metadata-token: $TOKEN" \
   http://169.254.169.254/latest/meta-data/instance-id
```

Useful endpoints for the in-VM AH agent:

- `meta-data/instance-id`, `meta-data/instance-type`,
  `meta-data/placement/region`, `meta-data/local-ipv4`,
  `meta-data/tags/instance/ah:session_id` (tags are only exposed via
  IMDS if `InstanceMetadataTags=enabled` at `RunInstances` time).
- `meta-data/iam/security-credentials/<role-name>` — short-lived STS
  credentials matching the attached instance profile.

**Always require IMDSv2.** IMDSv1 (no token) is the source of every
SSRF-to-AWS-takeover blog post from 2019–2021. Set
`MetadataOptions.HttpTokens=required` at `RunInstances` (see §1.1).
Reference:
[Use IMDSv2](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/configuring-instance-metadata-service.html).

For AH the in-VM agent only needs IMDSv2 to read its `ah:session_id`
tag (to identify itself when opening the reverse-SSH tunnel back to
the host). It does **not** need AWS credentials — the credential
boundary stays on the host.

## 4. Authentication models for the adapter binary

Four AWS auth shapes, in increasing maturity:

1. **IAM user with long-lived access keys** — `~/.aws/credentials`
   with `aws_access_key_id` + `aws_secret_access_key`. Simplest.
   Worst from a security view: a leaked key is full account compromise
   until rotated, and AWS strongly discourages long-lived user keys.
2. **Assumed IAM role** — the user has a base profile (long-lived
   key, SSO session, or instance role) and an `~/.aws/credentials`
   entry like `[ah-adapter] role_arn = arn:aws:iam::…:role/ah-adapter
source_profile = default`. The SDK transparently calls
   `sts:AssumeRole` to get 1-hour credentials.
3. **AWS IAM Identity Center (formerly AWS SSO)** — `aws configure sso`
   sets up a profile; `aws sso login` opens a browser; the SDK uses the
   resulting cached token. Recommended by AWS for human-driven
   workstations. Tokens expire (default 8 h, configurable).
4. **IAM Roles Anywhere** — mTLS-based: a private CA enrolled with
   IAM Roles Anywhere issues short-lived certs; the
   [`aws_signing_helper`](https://docs.aws.amazon.com/rolesanywhere/latest/userguide/credential-helper.html)
   exchanges the cert for STS credentials. Right answer for a
   long-running daemon on a bastion outside AWS — not for end-user
   workstations.

### Recommended profile for AH

For the workstation-side adapter, the recommendation is **IAM
Identity Center**, with **assumed-role** as the fallback for users
whose org doesn't have SSO. Both are surfaced to the adapter via the
standard `AWS_PROFILE` env var; the SDK does the rest. The adapter
should also accept `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY` for CI
test runs but emit a warning when long-lived keys are detected.

### Minimal IAM policy

The adapter needs to provision, snapshot, list, and tear down its own
resources, all scoped by the `ah:session_id` tag. Sketch:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Sid": "ReadEC2",
      "Effect": "Allow",
      "Action": [
        "ec2:DescribeInstances",
        "ec2:DescribeImages",
        "ec2:DescribeSnapshots",
        "ec2:DescribeVolumes",
        "ec2:DescribeSecurityGroups",
        "ec2:DescribeSubnets",
        "ec2:DescribeKeyPairs",
        "ec2:GetConsoleOutput",
        "ec2:GetConsoleScreenshot"
      ],
      "Resource": "*"
    },
    {
      "Sid": "ProvisionTagged",
      "Effect": "Allow",
      "Action": ["ec2:RunInstances", "ec2:CreateTags"],
      "Resource": "*",
      "Condition": {
        "StringEquals": { "aws:RequestTag/ah:managed": "true" }
      }
    },
    {
      "Sid": "MutateOnlyOwnTagged",
      "Effect": "Allow",
      "Action": [
        "ec2:TerminateInstances",
        "ec2:StopInstances",
        "ec2:StartInstances",
        "ec2:CreateImage",
        "ec2:CreateSnapshot",
        "ec2:DeleteSnapshot",
        "ec2:DeregisterImage",
        "ec2:DeleteVolume"
      ],
      "Resource": "*",
      "Condition": {
        "StringEquals": { "aws:ResourceTag/ah:managed": "true" }
      }
    }
  ]
}
```

This pattern (write a tag at create time, gate mutations by tag) is the
AWS-blessed least-privilege idiom for resource-scoped IAM.

## 5. Cost signal availability

Three sources, none real-time:

- **[AWS Pricing API](https://docs.aws.amazon.com/awsaccountbilling/latest/aboutv2/billing-permissions-ref.html)**
  (`pricing.us-east-1.amazonaws.com`, `pricing.ap-south-1.amazonaws.com`,
  `pricing.eu-central-1.amazonaws.com`). Returns the on-demand /
  reserved-instance / spot price for an SKU as flat JSON. Useful for
  **provisioning-time cost estimates** ("this t3.small in us-east-1 is
  $0.0208/h on-demand, ~$0.006/h spot"). It's a list of catalog
  prices, not your account's actual rate (no Reserved-Instance
  discounts).
- **[Cost Explorer API](https://docs.aws.amazon.com/cost-management/latest/userguide/ce-api.html)**
  (`GetCostAndUsage`). Daily granularity at best, 24–48 h lag.
  Filterable by tag if **cost-allocation tags** are activated for the
  `ah:session_id` key in Billing Console (manual one-time setup per
  account).
- **CloudWatch billing metrics** — even coarser; account-wide.

Practical AH UX:

- At provision: show estimated hourly cost from the Pricing API plus
  "TTL N h → estimated max $X.YZ".
- At destroy: report `billing_seconds = min(now, ttl) - launch_time`
  multiplied by the cached hourly rate. The **actual** billed amount
  only materializes in Cost Explorer ~24 h later; a background
  `cost-reconcile` op could update historical session costs then.

Per-instance billing tags need `TagSpecifications` covering
**both** `ResourceType=instance` and `ResourceType=volume` at
`RunInstances` time; otherwise volume tags must be added later via
`CreateTags`. Cost-allocation tags must be activated in the Billing
console (or via the [Billing API](https://docs.aws.amazon.com/awsaccountbilling/latest/aboutv2/activating-tags.html)).

## 6. Snapshot and restore semantics

- **EBS snapshot** (`CreateSnapshot`): incremental, content-addressed
  copy of an EBS volume's blocks to S3-backed snapshot storage. The
  first snapshot of a volume is a full copy; subsequent snapshots only
  store changed blocks. Cost: ~$0.05 / GB-month of changed data in
  `us-east-1`.
- **AMI** = one (root) snapshot + zero-or-more (data) snapshots +
  metadata (kernel id, virtualization type, ENA support, etc.).
  Created via `CreateImage` (snapshots the live instance) or
  `RegisterImage` (assembles an AMI from pre-existing snapshots).
- **Cost choice**: if you only need to restore to a fresh VM, an AMI
  is the right unit. If you only need to restore the data without
  re-launching, a bare EBS snapshot is cheaper (no AMI metadata
  overhead, no per-AMI fees) and faster — `CreateVolume
--snapshot-id …` then attach.

### Restore paths

- **From AMI**: `RunInstances --image-id ami-…` — restored VM has a
  new instance id, new private IP, new ENI.
- **From snapshot, attaching to existing VM**: `CreateVolume
--snapshot-id snap-… --availability-zone …` →
  `AttachVolume --instance-id i-… --device /dev/sdf` → inside the VM,
  mount.
- **From snapshot, new VM**: `RegisterImage` first, then
  `RunInstances`.

### Lifecycle policies

[Data Lifecycle Manager](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/snapshot-lifecycle.html)
can auto-expire snapshots after N days based on tags. The AH adapter
should tag every snapshot with `ah:expire_after=<ISO>` and either
manage expiry itself in `list`/`destroy` reconciliation or push a DLM
policy at first use.

## 7. Mocking strategies (cross-reference CV11)

### LocalStack Community vs Pro

[LocalStack](https://docs.localstack.cloud/aws/services/ec2/) runs as
a local Docker container exposing the AWS API on `localhost:4566`.
EC2 is one of the most heavily-covered services in the Community
(free) tier:

- **Covered in Community**: `RunInstances`, `DescribeInstances`,
  `Stop`/`Start`/`TerminateInstances`, `CreateTags`,
  `DescribeImages`, `CreateImage`, `Describe`/`Create`/`DeleteSnapshot`,
  `CreateSecurityGroup`, `CreateVpc`/`Subnet`, `GetConsoleOutput`,
  `DescribeInstanceStatus`, key-pairs. Since `2026.05.0`, LocalStack
  launches real Karpenter-style nodes (a Docker container per
  "instance"), so user-data scripts actually execute — useful for
  adapter tests that depend on cloud-init.
- **Pro-only or limited**: richer IMDS emulation, real EBS attachment
  with disk semantics, Spot fleets, capacity reservations, full IAM
  condition-key evaluation (Community does not simulate
  `aws:RequestTag/...` faithfully).
- Since `2026.03.0` an auth token is required to start LocalStack
  (free tier works but requires a free account).

For AH's CV1 needs, **LocalStack Community is sufficient** to cover
the round-trip protocol contract for `provision`, `list`, `destroy`,
`snapshot`, `restore`. IAM-policy-conditional behavior (§4) needs Pro
or real-cloud smoke tests.

### moto

[moto](https://docs.getmoto.org/) is an in-process Python mock — a
decorator (`@mock_aws`) hijacks `boto3` calls. EC2 coverage is
excellent for the happy paths the AH adapter would call: instance
lifecycle, tags, AMIs, snapshots, security groups, key pairs.
Limitations:

- User-data is stored but never executed.
- IMDSv2 is not emulated end-to-end (since there's no real VM).
- Some newer fields (instance metadata tags, post-2024 fleet types)
  lag the real API.

moto is the right tool for the **adapter unit tests** (call
`provision`, assert that the right SDK calls were issued, assert the
returned `vm_id` is well-formed) without spinning up a Docker
container.

### aws-sdk-rust + httpmock

[`httpmock`](https://docs.rs/httpmock) lets a Rust test intercept HTTP
calls and return canned responses. For the AH adapter (if implemented
in Rust — see §8), this enables **record-replay** tests: capture real
EC2 wire traffic once, replay forever. Coverage is exact (it's the
real SDK), but the test fixtures rot whenever the SDK adds new
required fields.

### Real-cloud smoke tests

Gated behind `--real-cloud`, scoped to a dedicated low-cost region
(`eu-north-1`), tagged `ah:test=true`, with a CloudWatch alarm + Lambda
reaper for anything alive after 1 h. Run on demand before each adapter
release, not on every PR.

## 8. Adapter binary candidate technologies

| Tech                     | Pros                                                                                                                                             | Cons                                                                                                                                                             |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Rust + `aws-sdk-ec2`** | Single static binary, no runtime deps, fast cold start, shares AH's existing Rust toolchain, fits the `ah-cloud-*` PATH-discovery model cleanly. | `aws-sdk-ec2` compiles ~50 k lines of generated code; binary size ~30 MB; long cold compile.                                                                     |
| **Python + `boto3`**     | Fastest iteration, batteries-included SDK, large mock ecosystem (moto).                                                                          | Requires Python on every end-user workstation; per-platform packaging gets messy (PyInstaller, shiv, conda).                                                     |
| **Shell + `aws` CLI**    | Zero SDK dep beyond `aws`, every operation is a CLI command, trivial to read/audit.                                                              | Per-call latency dominates (~500 ms cold for `aws` v2); error handling is JSON-parsing strings; auth state is the CLI's, harder to plumb config from stdin JSON. |

**Recommendation: Rust + `aws-sdk-ec2`.** AH already ships a Rust
binary, has Rust build infrastructure, and benefits from the single-binary
distribution model (drop `ah-cloud-aws` on PATH, done). The binary-size
cost is amortized across all AH users — they don't install it unless
they enable AWS. The compile-time cost is a CI problem, not a runtime
problem.

## 9. Common gotchas

- **`us-east-1` is special.** IAM, Route53, CloudFront, and the global
  S3 endpoint live there; the Pricing API has only three regional
  endpoints (`us-east-1`, `ap-south-1`, `eu-central-1`); fraud
  heuristics bite hardest.
- **vCPU service quotas.** Default On-Demand quota for "Standard
  instances" is **32 vCPUs per region per account** — three
  `m5.4xlarge` exhausts it. Catch `VcpuLimitExceeded` and surface a
  clear "request a quota bump" error.
- **Spot interruption is asynchronous.** AWS posts a 2-minute warning
  to IMDS (`meta-data/spot/instance-action`); the adapter itself gets
  no synchronous notification. The in-VM agent must poll IMDS and
  flush AHR events to the host before the VM dies.
- **SSH reachability needs**: VPC + subnet, route table with IGW (for
  public IP) or NAT (for private), a security group, and a public IP
  / EIP. AH's reverse-SSH model only needs **outbound** 22, so
  ingress can stay empty.
- **Orphan billing.** Terminated instances are free; orphaned EBS
  volumes (~$0.08/GB-mo), unattached Elastic IPs ($0.005/h), idle NAT
  gateways ($0.045/h) keep billing. Always set
  `DeleteOnTermination=true` on every volume.
- **IAM eventual consistency.** Newly-created roles take 5–10 s to
  propagate before `RunInstances --iam-instance-profile` accepts
  them. Retry with backoff on `Invalid IAM Instance Profile`.

## 10. Map to the AH adapter protocol

| AH op         | AWS API call(s)                                                                                                                                                                                                                                                   | Notes                                                                                                                                                                                                                                                                                                                                  |
| ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `version`     | none                                                                                                                                                                                                                                                              | Adapter returns `{adapter_name: "ah-cloud-aws", adapter_version: "0.1.0", protocol_version: 1}` from compiled-in constants.                                                                                                                                                                                                            |
| `provision`   | `ec2:RunInstances` (+ optional `ec2:CreateSecurityGroup`, `ec2:AuthorizeSecurityGroupEgress`, `iam:PassRole` for instance profile) → wait `instance-running` → `ec2:DescribeInstances` to read `PublicIpAddress`/`PrivateIpAddress`.                              | All tags applied via `TagSpecifications` in the `RunInstances` call (not a follow-up `CreateTags`) to avoid orphan-tag race. `expires_at` computed from caller's `ttl_seconds` and returned for the daemon's reaper.                                                                                                                   |
| `attach_disk` | `ec2:CreateVolume` (or `ec2:DescribeVolumes` if `disk_ref` is an existing volume id) → wait `volume-available` → `ec2:AttachVolume` → wait `volume-in-use`. The in-VM agent then mounts at `mount_path` (the adapter cannot run mount commands inside the guest). | Protocol gap: `mount_path` implies the adapter mounts; really it can only hot-attach the block device. Either rename to `device_hint`, or specify that the in-VM agent (not the adapter) mounts based on a callback.                                                                                                                   |
| `snapshot`    | If snapshotting a single volume: `ec2:CreateSnapshot`. If snapshotting the whole VM (root + data) as a re-launchable unit: `ec2:CreateImage` (preferred for restoration semantics). Wait `snapshot-completed`.                                                    | Suggest splitting into `snapshot_volume` and `snapshot_vm` — they have different cost and restore semantics.                                                                                                                                                                                                                           |
| `restore`     | If restoring a snapshot into a new VM: `ec2:RegisterImage` (if needed) → `ec2:RunInstances --image-id …` (essentially a re-provision). If restoring into an existing VM: `ec2:CreateVolume --snapshot-id …` → `ec2:AttachVolume`.                                 | The two paths return different shapes — protocol should allow `{vm_id}` (new VM) **or** `{disk_handle}` (attached volume).                                                                                                                                                                                                             |
| `destroy`     | `ec2:TerminateInstances` → wait `instance-terminated` → (optional) `ec2:DeleteSecurityGroup`, `ec2:DeleteVolume` for any non-root volumes the adapter created. Compute `billing_seconds` from `LaunchTime` to now.                                                | For `force=false`, refuse if any tag `ah:protected=true` is set.                                                                                                                                                                                                                                                                       |
| `list`        | `ec2:DescribeInstances --filters Name=tag:ah:managed,Values=true` (plus optional caller filters).                                                                                                                                                                 | Pagination — `NextToken` loop.                                                                                                                                                                                                                                                                                                         |
| `get_console` | `ec2:GetConsoleOutput` returns base64-encoded text of the last ~64 KB of serial console. `ec2:GetConsoleScreenshot` returns a base64 JPEG (works for HVM instances).                                                                                              | Protocol field `console_url_or_text` is too narrow: text **and** image are distinct media types, and AWS provides **no** stable console URL (the EC2 web console works through internal APIs not exposed to SDK callers). Suggest `{console_text?: base64, console_image?: base64, console_url?: string}` with at least one populated. |

### Protocol gaps flagged

- **No callback channel.** Spot interruption, instance status changes
  (`shutting-down` via API outside the adapter), and AMI build
  completion are async events the adapter can't push. CV13 needs a
  long-poll or webhook op (`watch` or `events`).
- **`disk_ref` is underspecified.** For AWS it could be a volume id,
  a snapshot id, or a `{size_gb, type, encryption}` spec.
- **No image-build op.** AH's lifecycle assumes images exist
  out-of-band. The adapter could expose `build_image` (wrap Packer or
  `ec2:CreateImage`) to make per-session base images first-class.
- **Quota / capacity errors are not modeled.** `VcpuLimitExceeded`,
  `InsufficientInstanceCapacity`, and `RequestLimitExceeded` are
  distinct failure modes; exit code `1` (retryable) lumps them with
  network blips. Suggest a structured `error.code` + `error.retry_hint_ms`.

## Sources

- [`RunInstances` API reference](https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_RunInstances.html)
- [`aws ec2 run-instances` CLI reference](https://docs.aws.amazon.com/cli/latest/reference/ec2/run-instances.html)
- [AWS SDK for Rust — EC2 examples](https://docs.aws.amazon.com/sdk-for-rust/latest/dg/rust_ec2_code_examples.html)
- [`aws-sdk-ec2` on crates.io](https://crates.io/crates/aws-sdk-ec2)
- [boto3 EC2 client docs](https://boto3.amazonaws.com/v1/documentation/api/latest/reference/services/ec2.html)
- [Packer Amazon plugin](https://developer.hashicorp.com/packer/integrations/hashicorp/amazon)
- [Use IMDSv2](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/configuring-instance-metadata-service.html)
- [IAM Identity Center (SSO) for AWS CLI](https://docs.aws.amazon.com/cli/latest/userguide/cli-configure-sso.html)
- [IAM Roles Anywhere credential helper](https://docs.aws.amazon.com/rolesanywhere/latest/userguide/credential-helper.html)
- [AWS Pricing API](https://docs.aws.amazon.com/awsaccountbilling/latest/aboutv2/price-changes.html)
- [Cost Explorer API](https://docs.aws.amazon.com/cost-management/latest/userguide/ce-api.html)
- [Data Lifecycle Manager](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/snapshot-lifecycle.html)
- [LocalStack EC2 service docs](https://docs.localstack.cloud/aws/services/ec2/)
- [LocalStack 2026.05.0 release notes](https://blog.localstack.cloud/localstack-for-aws-release-2026-05-0/)
- [moto documentation](https://docs.getmoto.org/)
- [Spot instance interruption notice](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/spot-instance-termination-notices.html)
