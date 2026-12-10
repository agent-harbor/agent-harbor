<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Adapters — pluggable backends for public and local clouds
status: Draft, Needs-Implementation
last_updated: 2026-11-22

---

## Summary

Extends the existing `VmOrchestrator` model
([Dev-VM-Sessions.md](Dev-VM-Sessions.md), `crates/ah-vm/`) from
local-hypervisor backends (Tart, Lima, UTM, QEMU, Hyper-V) to **cloud
backends** — both public (AWS, GCP, Azure, Oracle, Hetzner, OVH,
DigitalOcean) and "local cloud" software (Kubernetes, Nomad,
OpenStack). Adapters are **external executables** that conform to a
shared adapter-protocol contract, so the community can ship new
adapters without modifying the Agent Harbor core.

A cloud VM works transparently like a local one:

- AH host daemon (per Auto-Daemonization.md) drives the lifecycle.
- The cloud VM connects back to the daemon over an SSH tunnel.
- Recording events stream to the daemon via the same AHR protocol
  (Dev-VM-Sessions.md §AHR streaming).
- Starting points and snapshots are managed by the daemon.

> **Legacy transport — local-dev only.** The SSH-tunnel callback
> shown in this Summary and in the architecture diagram below is the
> interim Dev-VM-Sessions transport, retained for single-workstation
> local development. It is **not** the normative model for public
> clouds. The normative transport is the first-boot enrollment
> handshake plus the long-lived egress **QUIC** enrollment channel;
> the authoritative contracts are
> [Cloud-VM-Adapter-Protocol.md](Cloud-VM-Adapter-Protocol.md) (wire
> protocol) and
> [Cloud-VM-Bootstrap-Wire.md](Cloud-VM-Bootstrap-Wire.md)
> (credential bootstrap + enrollment). Read the SSH-tunnel references
> in this document as legacy context, not as the target design.

## Authoritative requirements

<!-- provenance: operator -->

These requirements record the operator's decisions of 2026-11-15
(CVA-AREQ1, CVA-AREQ2) and 2026-11-22 (CVA-AREQ3), made for milestone NSP10
of
[the Named Starting Points campaign](../milestones/2026-11-13-Named-Starting-Points.milestones.org).
They are authoritative: the design in this document follows them and may
not relax them. The operator may reverse any of these decisions later; until
the operator does, changing one needs the operator's approval, not only a
spec review. Each states the outcome, why it matters, and how satisfaction
is observed.

### CVA-AREQ1: Automatic starting-point selection never picks a cloud VM image

A cloud VM image (a starting-point artifact of kind `cloud-vm-image`) is
launched only when the task names its starting point exactly
(`from_snapshot` set to the starting point's id). Automatic selection
(`auto`, `clean`, `dirty`, or no selector) never picks one, even when it is
the only candidate or the newest one for the session's repository, branch
and commit.
_Why:_ cost safety. Every launch of a cloud image starts an instance that
costs money, so it must be the task author's explicit choice.
_Observed:_ `automatic_selection_never_picks_a_cloud_vm_image`
(`crates/ah-rest-server/src/executor/tests/mod.rs`): with an `aws-ec2` image
as the only and then the newest candidate, no automatic selector selects it,
while an exact selection does.

### CVA-AREQ2: A cloud VM image launch carries only the session's own provider key

A REST task launched in a cloud VM from its image sends the guest only the
session's own LLM provider key (the task's `llmProvider` key), mapped to the
agent's variables by the task executor's existing credential mapping. It
never sends the operator's own account files, the operator's own keys, or
the operator's Extensions entitlement. When the session's agent needs a
credential that cannot be carried this way, or the task requests Extensions,
the launch is refused before anything is booted (no `RunInstances`), with a
diagnostic that names what is missing.
_Why:_ credential privacy: a REST caller's session must not receive the
operator's credentials on a machine in the cloud. Refusing before the boot
is also cost safety: no instance is paid for an agent that could not run.
_Observed:_ `e2e_nsp10_cloud_route_sends_only_the_session_provider_key` and
`e2e_nsp10_cloud_route_refuses_credentials_it_cannot_carry_before_boot`
(`crates/ah-cli/tests/nsp10_cloud_image_route.rs`): the session's key
arrives in the agent run the enrolled guest receives, and no byte of a
planted operator account file, exported key or Extensions entitlement token
appears in any request EC2 received, in the decoded user data or in the
guest's request; a Claude session without a provider of its own, and a task
that requests Extensions, are refused with zero EC2 requests and a diagnostic.

### CVA-AREQ3: A session whose image is absent falls back to the plain base image and a bundle

Decided by the operator on 2026-11-22. Both the REST `cloud-vm-image` route
and `POST /api/v1/vm-sessions/launch` must be able to reach the
plain-base-image-plus-bundle fallback
([Targets without a session image](#targets-without-a-session-image-nsp7-nsp10))
when the session image is absent in the account or region, instead of
refusing the launch at the image lookup. The session's agent then runs on
the plain base instance
([Running a session on a plain base instance](#running-a-session-on-a-plain-base-instance-cva-areq3)).
CVA-AREQ1 still holds: automatic selection never picks a cloud VM image, and
only an exact selection launches one; the fallback changes what an exactly
selected or explicitly requested launch boots, never what is selected.
CVA-AREQ2's credential rule holds on the plain base instance as on the
image: the instance gets only the session's own provider key, through the
task executor's mapping, never in `UserData`, and a launch whose agent needs
a credential that cannot be carried this way is refused before
`RunInstances`.
_Why:_ a session should not fail only because its account or region holds
no session image (a new region, or an account the image was never published
to); the bundle transport of NSP-AREQ7 exists for such targets. Cost safety
and credential privacy stay with CVA-AREQ1 and CVA-AREQ2.
_Observed (milestone NSP10 deliverable 5):_
`e2e_nsp10_rest_cloud_image_route_falls_back_to_plain_ami` and
`e2e_nsp10_vm_sessions_launch_falls_back_to_plain_ami`
(`crates/ah-cli/tests/nsp10_plain_ami_fallback.rs`). With no tagged image in
the recorded account, each route launches the declared plain base image.
The session's agent runs on the local VM standing in for the instance, and
its exit code and output reach the session's records. No byte of the
provider key appears in the `UserData` or any EC2 request. With a tagged
image present, the image path is taken. A failed lookup launches nothing.
An artifact naming its own AMI is launched as it is. Automatic selection
still never picks a cloud image.

_Note on "and a bundle" (manager decision 2026-11-22, option A; the
requirement's wording above is unchanged):_ the fallback delivers a
starting-point bundle only where the session names a starting point, which
no REST route can express today. A
REST session that names none gets the plain base image and the session
runtime, which is what the session image gives it. Binding REST sessions to
named starting points is milestone NSP12 ([What the fallback delivers for a
REST session](#running-a-session-on-a-plain-base-instance-cva-areq3)).

_Note on the session's agent (operator decision 2026-11-24, relayed by the
manager; the requirement's wording above is unchanged):_ the agent CLIs are
baked into the session image, pinned by version and SHA-256 ([Cloud VM Base
Images §3.0, Agent CLIs](Cloud-VM-Base-Images.md#agent-clis)). The plain
base image fallback installs **no** agent, so it serves only sessions whose
agent is already on the plain base image or that need none ("The agent
CLI" in [Running a session on a plain base
instance](#running-a-session-on-a-plain-base-instance-cva-areq3)).

## Why external executables (not in-tree backends)

Each cloud has its own SDK, auth model, and quirks. Embedding all of
them in `crates/ah-vm/` would:

- Drag in dozens of provider SDKs as crate dependencies.
- Make it impossible for the community to add a new provider without
  forking AH.
- Tie release cycles together (a new GCP SDK bumps an AH release).

The external-executable model decouples them. An adapter is a single
binary or script discovered on PATH (e.g. `ah-cloud-aws`,
`ah-cloud-kubernetes`) that:

1. Reads a JSON request on stdin and platform-specific config from env
   or files.
2. Performs the requested cloud operation (provision VM, snapshot,
   destroy, etc.).
3. Writes a JSON response to stdout.
4. Exits with a standard exit code (`0` = success, `1` = retryable
   transient error, `2` = permanent error, `3` = adapter misconfig,
   etc.).

This is similar to git's "subcommand binary discovered on PATH" model
(`git foo` invokes `git-foo`) and to CNI plugins for Kubernetes.

## Non-goals

- **Replacing cloud-provider CLIs.** Adapters delegate to the official
  SDK or CLI under the hood where possible. AH does not re-implement
  the wire protocols.
- **Running AH _inside_ a cloud VM** (the cloud VM is the executor;
  the daemon runs on the user's workstation or a fixed bastion). This
  could change in a future "cloud daemon" milestone but is out of
  scope here.
- **Cloud cost optimization.** Adapters report provisioning cost
  signals where available, but AH does not auto-shutdown to save
  money (yet).

## Crash-safe lifecycle

Cloud VMs cost money the moment they are provisioned. AH must
guarantee:

- Every provisioning event is **persisted before the cloud API call
  begins** (the `recordings_index`-equivalent for VM rows). On daemon
  restart, AH discovers all unfinalized provisioning attempts and
  reconciles with the cloud (delete if not needed, attach if still
  needed).
- A pre-provisioning **shutdown timer** is registered so that an AH
  crash within the next N minutes still results in VM teardown. **For
  any paid cloud this timer MUST be enforced by a mechanism that
  survives the AH daemon's own crash** — a cloud-native TTL /
  self-deleting resource (`ttl_enforcement` ∈ {`cloud_delete`,
  `cloud_deallocate`, `cluster_cronjob`, `nomad_periodic`, `heat_stack`},
  per [Cloud-VM-Adapter-Protocol.md §4.2](Cloud-VM-Adapter-Protocol.md#42-ttl-request--response))
  or an independent out-of-process reaper with its own liveness. The
  in-process `daemon_reaper` alone does **not** satisfy this: a daemon
  that crashes stops reaping. If neither a cloud-native TTL nor an
  independent reaper is available for the target substrate, provisioning
  on a paid cloud **fails closed** rather than creating a VM a daemon
  crash would leak indefinitely (an `in_vm` timer MAY back it up but is
  not sufficient alone — a VM that never boots would leak).
- Cleanup-on-restart logic applies symmetrically to **local VMs** —
  this fixes the orphan-Tart-VM problem that prepare.sh's
  manual-iteration model has bumped into already.

## Architecture

```
┌────────────────────────────────────────────────────────────────────┐
│  HOST                                                             │
│  ┌─────────────────────────────────────────────────────┐          │
│  │  ah server                                          │          │
│  │  - VmLifecycleManager (persisted in SQLite)         │          │
│  │  - Discovers adapters by name on PATH               │          │
│  │  - Sends JSON request to ah-cloud-<provider> stdin  │          │
│  │  - Tracks the resulting VM's external id            │          │
│  │  - Sets shutdown-timer / TTL on the cloud resource  │          │
│  └─────────────────┬───────────────────────────────────┘          │
│                    │                                              │
│                    │ stdin: ProvisionRequest JSON                 │
│                    ▼                                              │
│  ┌─────────────────────────────────────────────────────┐          │
│  │  ah-cloud-aws (external binary, NOT in-tree)        │          │
│  │  - Wraps boto3/aws-cli/aws-sdk-rust                 │          │
│  │  - Returns: ProvisionResponse on stdout             │          │
│  └─────────────────┬───────────────────────────────────┘          │
│                    │                                              │
│                    ▼                                              │
│              cloud API                                            │
└────────────────────┼──────────────────────────────────────────────┘
                     │
                     ▼
                 ┌──────────────┐
                 │ Cloud VM     │ ◄──── SSH tunnel ────── back to host
                 │  with `ah`   │       (same as Dev-VM-Sessions     │
                 │  binary &    │        host-daemon model)          │
                 │  agents      │                                    │
                 └──────────────┘
```

_Diagram is **legacy (local-dev only)**: the SSH-tunnel callback is
the interim Dev-VM-Sessions transport. In the normative design the
cloud VM enrolls at first boot and opens an egress **QUIC**
enrollment channel back to the server — see
[Cloud-VM-Adapter-Protocol.md §8](Cloud-VM-Adapter-Protocol.md#8-in-vm-enrollment-handshake)
and [Cloud-VM-Bootstrap-Wire.md §9](Cloud-VM-Bootstrap-Wire.md#9-bootstrap-lifecycle-and-handoff-to-the-enrollment-agent-daemon)._

## Adapter protocol (draft — finalized in Phase 2 milestones)

> **Non-normative overview.** The op table and the `provision.bootstrap`
> shape in this section are an illustrative early sketch. The
> **normative** wire protocol — canonical op set, request/response
> schemas, and the one true `BootstrapPayload`/`SecondStageDescriptor`
> shape — lives in
> [Cloud-VM-Adapter-Protocol.md](Cloud-VM-Adapter-Protocol.md) and
> [Cloud-VM-Bootstrap-Wire.md](Cloud-VM-Bootstrap-Wire.md), backed by
> the [`crates/ah-cloud-adapter-proto/`](../crates/ah-cloud-adapter-proto/)
> type battery. Where this document and those disagree, they win.

Every adapter speaks a versioned JSON protocol over stdin/stdout.
**Operations** the daemon may request:

| Op            | Request fields                                                     | Response fields                                     |
| ------------- | ------------------------------------------------------------------ | --------------------------------------------------- |
| `version`     | —                                                                  | `{adapter_name, adapter_version, protocol_version}` |
| `provision`   | `{image_ref, size_class, region, bootstrap, tags, ttl_seconds, …}` | `{vm_id, public_ip, internal_ip, expires_at}`       |
| `attach_disk` | `{vm_id, disk_ref, mount_path}`                                    | `{disk_handle}`                                     |
| `snapshot`    | `{vm_id, label}`                                                   | `{snapshot_id}`                                     |
| `restore`     | `{snapshot_id, …}`                                                 | `{vm_id, …}`                                        |
| `destroy`     | `{vm_id, force: bool}`                                             | `{destroyed_at, billing_seconds}`                   |
| `list`        | `{filter}`                                                         | `{vms: [{vm_id, state, tags, created_at}, …]}`      |
| `get_console` | `{vm_id}`                                                          | `{console_url_or_text}`                             |

A `protocol_version` field on every response lets the daemon
negotiate. The schema lives in a small core crate
`crates/ah-cloud-adapter-proto/` (TBD by Phase 2).

### `provision.bootstrap` — per-instance credential injection

Cloud VM images are public artifacts and MUST NOT carry baked-in
secrets. The `bootstrap` field on the provision request is the
per-instance payload that the adapter is required to render into
the cloud provider's native first-boot configuration channel
(`user-data` for AWS/GCP/Azure/Oracle/Hetzner/OVH/DigitalOcean,
the per-VM cloud-init seed for KubeVirt / Nomad / OpenStack, and
the equivalent metadata mount for local Tart/Lima/QEMU). The
in-image bootstrap services consume the payload at known paths
and discard it after first boot.

Bootstrap payload shape (illustrative — **non-normative**; the
canonical field names and structure are the `BootstrapPayload` of
[Cloud-VM-Bootstrap-Wire.md §2](Cloud-VM-Bootstrap-Wire.md#2-canonical-bootstrap-payload),
where `creator_ssh_pubkey`/`creator_ssh_from` appear as the nested
`creator.ssh_authorized_key`/`creator.ssh_from_cidrs`):

```json
{
  "creator_ssh_pubkey": "ssh-ed25519 AAAA…",
  "creator_ssh_from": ["203.0.113.0/24"],
  "enrollment": {
    "server_url": "https://ap.example.com",
    "server_spiffe_id": "spiffe://example.org/ah/serve",
    "tenant_id": "acme",
    "project_id": "prod",
    "token": "eyJ…",
    "token_jti": "01HVZK…",
    "token_expires_at": "2026-06-10T13:00:00Z",
    "iid_attestor": "aws_iid"
  }
}
```

- `creator_ssh_pubkey` is an **ephemeral, per-VM** ED25519 public
  key generated by the daemon. The matching private key lives only
  in the daemon's memory (or `$XDG_RUNTIME_DIR` with `0600`) for
  the VM's lifetime and is discarded on destroy. The in-image
  cloud-init writes it to `~admin/.ssh/authorized_keys` and SHOULD
  pin it with `from="…"` matching `creator_ssh_from`. This
  credential exists for break-glass administrative actions
  (debug stuck enrollment, post-mortem) only — it is NOT used for
  routine operations, which ride the QUIC enrollment channel
  instead.
- `enrollment.token` is a short-lived JWT minted by the server,
  scoped to a single VM (`token_jti` is single-use; replay MUST be
  rejected) and a single tenant/project. The in-image
  `ah executor enroll` service redeems it for an X.509 SVID + trust
  bundle (directly or via SPIRE workload registration). After
  redemption the token grants no further privilege.
- `enrollment.iid_attestor`, when set, tells the in-image bootstrap
  to substitute the JWT step with the cloud's native instance
  identity document (AWS IMDSv2, GCP metadata, Azure managed
  identity, …). The server then validates the IID against the
  cloud's signing keys instead of the JWT. Preferred where
  available because it removes the token from the trust path.
- Per-session credentials the agent needs _after_ enrollment
  (LLM tokens, Git forge tokens, the in-tree credential manifest)
  are NOT carried in `bootstrap`. They are delivered over the
  established QUIC channel as part of the
  `ExecutorControl.LaunchSession` payload, so they ride the same
  mTLS-authenticated, tenant-scoped path as every other RPC.

Adapters that cannot accommodate first-boot user-data (rare;
some custom-VM environments) MUST surface this as a
`PERMANENT_ERROR` from `provision`; falling back to baked-in
secrets is not an acceptable degradation.

See [REST-Service/API.md §"Credential bootstrap for cloud VM
images"](REST-Service/API.md#credential-bootstrap-for-cloud-vm-images)
for the protocol-level rationale.

## The in-tree AWS EC2 adapter

The external-executable model above is the long-term shape. Until it
lands, the AWS adapter is in-tree (`crates/ah-cloud-vm/src/aws.rs`,
behind `--vm-orchestrator aws-ec2` and the daemon's cloud launcher), and
this section is its contract. It serves NSP-AREQ9 of
[Named-Starting-Points.md](Named-Starting-Points.md), and is proven
against mocks and recorded API shapes before any real launch
(NSP-AREQ8).

### Credentials

Credentials are resolved in this order, the AWS SDKs' standard chain
([standardized credential providers](https://docs.aws.amazon.com/sdkref/latest/guide/standardized-credentials.html)):

1. **Environment**: `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, with
   `AWS_SESSION_TOKEN` when the keys are temporary.
2. **Shared profile**: the profile `AWS_PROFILE` names (default
   `default`), from the shared credentials file
   (`AWS_SHARED_CREDENTIALS_FILE`, default `~/.aws/credentials`, sections
   `[name]`) and the shared config file (`AWS_CONFIG_FILE`, default
   `~/.aws/config`, sections `[profile name]`; the default profile is
   `[default]`). Within the profile, in order: static keys (credentials
   file first, then config file); `credential_process`
   ([process credentials](https://docs.aws.amazon.com/sdkref/latest/guide/feature-process-credentials.html)),
   whose command line is split into words without a shell; and, for a
   profile the AWS CLI logs in to (it names `sso_session`,
   `sso_start_url` or `login_session`: `aws sso login`, `aws login`),
   `aws configure export-credentials --profile <name> --format process`,
   which prints the same JSON document. A helper that fails, times out
   (60 s) or prints anything but a `Version: 1` document is an error
   naming the helper; the chain does not fall through to other
   credentials behind a broken one.
3. **EC2 instance role (IMDSv2)**: `PUT /latest/api/token`, then
   `GET /latest/meta-data/iam/security-credentials/` and the role's
   document, each with the session token
   ([instance metadata credentials](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instance-metadata-security-credentials.html)).
   `AWS_EC2_METADATA_SERVICE_ENDPOINT` overrides the endpoint and
   `AWS_EC2_METADATA_DISABLED=true` turns the source off. The source is
   tried once, without retries, with a one-second bound on the
   connection and on each response (the AWS SDKs' default
   [IMDS client settings](https://docs.aws.amazon.com/sdkref/latest/guide/feature-imds-client.html)),
   so a host that is not an EC2 instance fails it quickly.

The region is `AWS_REGION`, else `AWS_DEFAULT_REGION`, else the
profile's `region` in the config file, else (for instance-role
credentials) the instance's placement region, else `us-east-1`. A named
profile's region is read only from `[profile name]`; a config-file
section written `[name]` is not that profile.

Building the adapter performs no network I/O and runs no credential
helper: the chain runs on the first request that needs credentials. The
daemon builds its cloud adapters while it starts (image GC, the
reconciler, the operations worker, the pre-warm loop), and nothing on
that path waits for credential resolution, so an instance-metadata probe
cannot hold up the daemon's start on a host that is not an EC2 instance.
Building the adapter fails, reporting AWS as not configured on that host,
only when no source of the chain is configured at all, which is decided
from the environment and the shared files alone: environment keys; a
profile that names static keys, a `credential_process` or an AWS CLI
login; or, for the instance role, an `AWS_EC2_METADATA_SERVICE_ENDPOINT`
override or local evidence that the host is an EC2 instance (on Linux,
the DMI system or board vendor `Amazon EC2`, or a Xen hypervisor UUID
starting with `ec2`, as
[identifying an EC2 instance](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/identify_ec2_instances.html)
describes; elsewhere only the override counts). A configured source that
then fails (a helper that exits non-zero, an unreachable metadata
service) fails the request that needed the credentials, naming the
source, and the next request tries again.

Temporary credentials carry an expiry. The adapter resolves the chain
again before signing a request when its credentials expire within five
minutes, not only once when the daemon starts (the daemon builds its
AWS adapter once, so this is what keeps a long-running daemon working
past the lifetime of the temporary credentials it started with); a
failed re-resolution keeps the old credentials while they are still
valid and fails the request once they are not. Long-lived keys (no
expiry) are not re-resolved. Re-resolution never changes the region the
first resolution settled on.

#### Minted sessions (`credential.source`)

The chain above is what the adapter uses, unchanged, when the host
configuration has no `[cloud.aws.credential]` table and the vault holds no
`aws-provisioner` credential (logged as `legacy-ambient (not
contract-conformant)`), or when `credential.source` is `auto`, `env`, `file`
or `imds`. With no table and that credential in the vault, the contract's
default `vault-static-key` is used instead (the compatibility rule of
`credential.source`, in the contract's "Configuration"). The five
sources of the AWS account contract (`vault-static-key`, `roles-anywhere`,
`profile`, `web-identity`, `ambient`) instead mint a **one-hour STS session
named after the launch, narrowed by a session policy to the launch's run tag**,
on the first request and again before it expires, and sign every EC2 call
with it. Their parameters, exchanges and the vault credential they read are
in [Cloud-VM-AWS-Account-Contract.md § Credential
details](Cloud-VM-AWS-Account-Contract.md#credential-details). The
`profile` source is the profile chain above, with its section rule (`[name]`
in the credentials file, `[profile name]` in the config file); the shared
helper `creds::read_profile_section` applies the same rule for other
callers.

An adapter on a minted session also puts the contract's tags (`ah:managed`,
`ah:run`, `ah:session`, `ah:deadline`, `ah:owner`; AWC-AREQ4) on everything
it creates, in the create call itself: the instance, its volumes and network
interface in `RunInstances`, an image and its snapshots in `CreateImage`. The
deadline is the session's lifetime deadline clamped to the request time plus
`limits.max_deadline` (`[cloud.aws.limits]`; with none, that cap itself),
and only a deadline a caller explicitly requests beyond the cap is
refused before any AWS call
([Cloud-VM-AWS-Account-Contract.md § Tags and the
deadline](Cloud-VM-AWS-Account-Contract.md#tags-and-the-deadline)).
Before its `RunInstances` such a launch also counts the account's
`ah:managed` instances (`DescribeInstances` by that tag and the `pending`,
`running` and `stopping` states, every page) and their vCPUs
(`DescribeInstanceTypes`), and is refused when one more instance would
pass `limits.instances` or the requested type's vCPUs would pass
`limits.vcpus` (`[cloud.aws.limits] instances` and `vcpus`, 4 and 8 by
default; the same section).
Every
resource id such a create returns is appended to the run's ledger and synced
before the create returns, and the run's teardown reads the ledger to know
what to remove ([Cloud-VM-AWS-Account-Contract.md § The
ledger](Cloud-VM-AWS-Account-Contract.md#the-ledger)).

### Request signing

Every request is signed with Signature Version 4
([signing elements](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_sigv-signing-elements.html)).
`x-amz-security-token` is one of the signed headers whenever a session
token is present. There is no unsigned request path, whatever the access
key id. The signer is proven against AWS's published SigV4
test suite, vendored under `third_party/aws-sig-v4-test-suite/`.

### Launch parameters

`RunInstances` carries these optional parameters
([RunInstances](https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_RunInstances.html))
when they are set, and none of them otherwise, so the account's
defaults apply. The instance metadata options are the exception: every
launch sends them, and an unset `require-imdsv2` requires IMDSv2 (below).
They come from the host's `[cloud.aws]` configuration
([Configuration.md](Configuration.md)), overlaid field by field with the
launch's own options; a launch's requested disk size is the root volume
size when its options name none. A launch's own options are the
adapter's per-launch `AwsLaunchOptions`, its requested CPU count and
disk size, and a plain user-data launch's flavor (its instance type).
The session launch handoff (`vm-sessions/launch`) carries none of them
to the operations worker today, so a session's instance is shaped by
`[cloud.aws]` alone; carrying per-session launch options through the
outbox is not yet specified.

| Setting                                        | Request parameters                                                                                                                                                                                     |
| ---------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `instance-type`                                | `InstanceType` (a launch's explicit type or CPU-count sizing wins)                                                                                                                                     |
| `subnet-id`                                    | `SubnetId`                                                                                                                                                                                             |
| `security-group-ids`                           | `SecurityGroupId.N`                                                                                                                                                                                    |
| `key-name`                                     | `KeyName`                                                                                                                                                                                              |
| `iam-instance-profile`                         | `IamInstanceProfile.Arn` for an ARN, else `IamInstanceProfile.Name`                                                                                                                                    |
| `root-volume-size-gb`, `root-volume-encrypted` | `BlockDeviceMapping.1` on the AMI's root device (`DescribeImages` `rootDeviceName`): `Ebs.VolumeSize`, `Ebs.Encrypted`                                                                                 |
| `architecture`                                 | no `RunInstances` parameter; it is the architecture of the base image the launcher looks up ([Base image lookup](#base-image-lookup))                                                                  |
| `require-imdsv2`                               | always: `MetadataOptions.HttpEndpoint=enabled`; `MetadataOptions.HttpTokens=required` (IMDSv2) with `MetadataOptions.HttpPutResponseHopLimit=1`, unless `false`: then `HttpTokens=optional`            |
| `associate-public-ip`                          | `NetworkInterface.1.AssociatePublicIpAddress`; the subnet and security groups then move onto that interface (`NetworkInterface.1.SubnetId`, `NetworkInterface.1.SecurityGroupId.N`), as EC2 requires   |
| `plain-base-ah-binary`                         | no `RunInstances` parameter; the static `ah` a session on the plain base image is given over SSH ([Running a session on a plain base instance](#running-a-session-on-a-plain-base-instance-cva-areq3)) |

**IMDSv2 by default.** A session's `UserData` carries its enrollment token,
and an instance whose metadata service allows IMDSv1 hands it to any
unauthenticated request, an SSRF-forged `GET` included
([Cloud-VM-Bootstrap-Wire.md §3](Cloud-VM-Bootstrap-Wire.md#3-per-platform-wire-mapping),
AWS row: "IMDSv2 token required (set as instance metadata option)";
[Cloud-VM-Adapter-Protocol.md](Cloud-VM-Adapter-Protocol.md) §3.2.3, "IMDSv1 AWS").
So a launch requires IMDSv2 unless `require-imdsv2 = false` opts out
explicitly; leaving the key unset is not an opt-out, and an opted-out launch
is logged as a warning. The hop limit of 1 gives an IMDSv2 token only to a
process in the instance's own network namespace, not to a container behind
a bridge network (one hop more), so such a container cannot read the
`UserData` either; it is the
one-click launchers' value ([One-Click-Cloud-Launchers.md](One-Click-Cloud-Launchers.md))
and EC2's own default for an AMI without `ImdsSupport: v2.0` (whose default
is 2). The options are sent explicitly because a launch's own values
override both the AMI's and the account's IMDS defaults
([instance metadata options](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/configuring-instance-metadata-options.html),
[IMDS for new instances](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/configuring-IMDS-new-instances.html)).
The bootstrap renderer's AWS row records the same requirement
(`imds_token_required_at_launch` in `crates/ah-cloud-bootstrap/src/platforms.rs`),
and the adapter takes its default from it.

An unknown `[cloud.aws]` key or a value of the wrong type is an error
naming the key: an instance is never launched with a parameter silently
dropped. So is a reference EC2 could never accept, because the adapter
creates none of these resources and only names them: `subnet-id` must be
`subnet-` and `security-group-ids` entries `sg-` followed by lowercase
letters and digits (`RunInstances` takes group ids, never names);
`key-name` is 1 to 255 printable ASCII characters (EC2's key pair name
constraint); `iam-instance-profile` is an instance profile's name (1 to
128 of letters, digits and `+=,.@_-`) or its ARN
(`arn:<partition>:iam::<12-digit account>:instance-profile/[<path>/]<name>`;
a role's ARN is refused). The host's `[cloud.aws]` is checked when it is
read, before any AWS call; a launch's options overlaid on it are checked
again before the launch mints its session and before any create call
([RunInstances](https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_RunInstances.html),
[CreateKeyPair](https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_CreateKeyPair.html),
[IAM identifiers](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_identifiers.html)).

**The settings the AWS account contract needs** (AWP2 of
`milestones/2026-11-25-AWS-Provisioning-Contract.milestones.org`, which
closed this section's earlier open items: subnet, security group, key
pair, instance profile and disk settable). Each is settable here and, on a
launch through a minted session, sent with the contract's own launch
parameters:

- **Subnet and security groups**: the contract's `network.mode`.
  `default-vpc` sets neither (a per-run group is created in the default
  VPC); `given` sets `security-group-ids` (used as they are, no per-run
  group) and usually `subnet-id`; `managed` sets `subnet-id` to the
  module's subnet, and the per-run group is created in that subnet's VPC.
  With `associate-public-ip` they move onto the network interface, as
  above.
- **Instance profile**: the contract's optional guest instance profile
  (AWC-AREQ3; the provisioner may pass only that role). Unset by default:
  a session instance gets no instance profile.
- **Disk**: `root-volume-size-gb` and `root-volume-encrypted` go on the same
  root mapping as the contract's `Ebs.DeleteOnTermination=true`. The
  contract's `limits.volume_gib` (largest volume) is
  `[cloud.aws.limits] volume-gib` (default 100): a launch through a minted
  session whose configured or requested root volume is larger is refused
  before any create call, naming the key, and the permission boundary
  (AWC-AREQ5 L5) is the backstop. A launch that names no size keeps the
  image's own root volume and is not checked by `ah` (a known limitation:
  only the boundary bounds it); see the contract's "Launch parameters" →
  "Volume size".
- **Key pair: not required by the contract.** A session's SSH access (the
  plain base path) uses a client key and host key minted per launch and
  delivered in the user data, so no EC2 key pair is involved; `key-name`
  stays an optional reference to an operator's existing key pair, which a
  launch never creates or deletes.

Through a minted session (the AWS account contract), a launch also gets
the contract's launch parameters
([Cloud-VM-AWS-Account-Contract.md](Cloud-VM-AWS-Account-Contract.md#launch-parameters)):
`InstanceInitiatedShutdownBehavior=terminate` and the guest's dead-man in
its user data on every launch, the root volume's mapping with
`Ebs.DeleteOnTermination=true`, the region and instance-type allowlists of
`[cloud.aws.limits]`, and, without configured `security-group-ids`, a
per-run security group admitting `[cloud.aws.network] ingress` only.

`get_vm` and `list_vms` always call `DescribeInstances`: the state,
public IP (`ipAddress`), private IP and architecture are the instance's
own, as EC2 reports them now, never remembered from the launch. EC2's
`arm64` is reported as `aarch64`. `list_vms` lists the instances that
carry the `ah-vm-id` tag, without terminated or terminating ones.

### Base image lookup

A launch whose image is an `ami-…` id boots that AMI. Any other image
names the Agent Harbor base image
([Cloud-VM-Base-Images.md](Cloud-VM-Base-Images.md) §1, §2.2): `default`
(the sentinel a launch without an image passes), `agent-harbor-base-<arch>`
(the newest image of a channel) or `agent-harbor-base-<arch>-<version>`
(one version, deprecated or not), each optionally suffixed `@<channel>`
(`edge`, `stable` or `lts`; `stable` when absent). The architecture is the
one the reference names, else `[cloud.aws] architecture` (EC2's `arm64` is
AH's `aarch64`), else `x86_64`; a reference that names an architecture
other than the configured one is refused, as is any other image string.

The launcher calls `DescribeImages` for the account's own images
(`Owner=self`) carrying the `ah-name` tag key and of the requested EC2
`architecture`, and selects among them on its side. An image matches when
its tags say `ah-name=agent-harbor-base-<arch>`, `ah-arch=<arch>`, the
requested `ah-channel`, and a well-formed `ah-version` (the requested one,
when the reference pins one), and EC2's own `architecture` attribute is the
requested architecture: the tag is what the image was published as, the
attribute what it boots as, and a mislabelled image is never launched.
Among the matches the newest `ah-version` wins, compared field by field as
numbers; equal versions are ordered by `creationDate` (newest first) and
then by image id, so the choice does not depend on the order EC2 lists
images in. A reference that does not pin a version names the newest
**non-deprecated** image ([Cloud-VM-Base-Images.md](Cloud-VM-Base-Images.md)
§1.1): an image whose `deprecationTime` is at or before the time of the
lookup is passed over (a `deprecationTime` that is not a timestamp counts as
deprecated), and an image deprecated only in the future is still current. A
pinned version launches its image, deprecated or not. EC2 lists an owner's
deprecated images to that owner whatever `IncludeDeprecated` says
([DescribeImages](https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeImages.html)),
so the launcher does not send the parameter and decides on the timestamp.
When nothing matches the launch is refused before
`RunInstances`, and the error lists every image `DescribeImages` returned
with its tags and the reason it was passed over (for a deprecated one,
`deprecated since <time>`). The session base image
template (`infra/packer/aws-session-base.pkr.hcl`) applies exactly these
tags. A launch that can fall back to a plain base image asks
the same lookup first (`find_session_image`): its answer that no image
matches is what declares the target as offering none ([Targets without a
session image](#targets-without-a-session-image-nsp7-nsp10)), while a
failed request remains an error.

### Guest callbacks and the server TLS pin

A cloud guest calls the server back over the network, so it cannot use
the loopback URLs the daemon knows itself by. For an `aws-ec2` launch the
daemon's cloud launcher replaces the host of the daemon's REST (server)
and fleet URLs with the server's configured public address,
`cloud.public-address` (a host name or IP address; scheme and ports are
kept), and refuses the launch, naming the setting, when none is
configured. The other public-cloud adapters adopt the same rule when
their own adapter work does; until then their launches are unchanged.

The launch also carries `server_tls_pin_sha256`, the SHA-256 of the
leaf certificate (DER) the daemon's fleet listener serves, as
[Cloud-VM-Bootstrap-Wire.md §2](Cloud-VM-Bootstrap-Wire.md#2-canonical-bootstrap-payload)
defines the pin; the listener keeps it current when its certificate
rotates. When the daemon runs no fleet listener (`ah daemon serve`), a
pin the launch request itself carries is used instead. A launch with
no pin is refused before anything is created (no operation is
enqueued, so `RunInstances` is never called). The guest checks the
server against the pin before it sends its enrollment token, so a
wrong pin fails the enrollment closed.

The daemon must be reachable at the public address on its REST and fleet
ports; binding and exposing them is deployment work outside this
contract.

The pin covers the fleet listener's certificate only. An AWS launch
always carries its bootstrap payload in band (`UserData`) and never
uses the second-stage fetch of
[Cloud-VM-Bootstrap-Wire.md §5](Cloud-VM-Bootstrap-Wire.md#5-payload-too-large-fallback-second-stage-fetch),
so no AWS guest dials the REST pickup endpoint, whose certificate this
pin does not cover. The rendered payload (the `#cloud-config` document
before its base64 encoding) must stay at or under 8 KiB; the adapter
refuses a larger one before any EC2 request, naming its size and the
limit. Session credentials and other large data travel after
enrollment, over the enrolled guest's connection
([CVA-AREQ2](#cva-areq2-a-cloud-vm-image-launch-carries-only-the-sessions-own-provider-key)).
This is the operator decision of 2026-11-16, recorded with its reasons
in [Cloud-VM-Bootstrap-Wire.md §3](Cloud-VM-Bootstrap-Wire.md#3-per-platform-wire-mapping)
(AWS note); the operator may reverse it once the daemon serves a pickup
listener with a certificate of its own to pin.

### Cloud VM image starting points

A REST task may name a starting point whose selected artifact is a
`cloud-vm-image` exactly (`from_snapshot` set to the starting point's
id). Automatic selection never picks a cloud image
([CVA-AREQ1](#cva-areq1-automatic-starting-point-selection-never-picks-a-cloud-vm-image)):
the task executor removes cloud images from the candidates before any
automatic selector looks at them (and its runtime selectors map only the
`local` and `devcontainer` runtimes, to OCI images, besides).
The task executor routes an exactly selected one to the cloud VM image
launcher, which launches it through the daemon's cloud launcher for
provider `aws-ec2`, the provider whose guest callbacks are derived from
`cloud.public-address`. The launch takes the same path as
`POST /api/v1/vm-sessions/launch`, called in process by the daemon: the
server mints the instance's bootstrap token, reserves its lease, and the
operations worker calls `RunInstances` with the artifact's AMI as
`ImageId` and the BI1 payload as `UserData`; the server waits for the
guest to enroll and runs the session's agent and prompt there as a child
VM session whose parent is the task's session, then tears the instance
down. The guest runs the session's agent from the agent CLIs the session
image carries ([Cloud VM Base Images §3.0, Agent
CLIs](Cloud-VM-Base-Images.md#agent-clis); OpenCode today). A session whose
agent the image does not carry fails as "The agent CLI" in [Running a
session on a plain base
instance](#running-a-session-on-a-plain-base-instance-cva-areq3) describes.
The task's session completes when the child's agent exits with 0
and fails otherwise, with a delegation event naming the child; a launch
that is refused, or whose guest does not enroll before its bootstrap
token expires, fails the session with the reason. A cloud image cannot
take a dirty source-only delta first.

Credentials
([CVA-AREQ2](#cva-areq2-a-cloud-vm-image-launch-carries-only-the-sessions-own-provider-key)):
the child gets the session's own LLM provider key and endpoint, in the
variables a launch of the same agent on the server's host gets
(`cloud_guest_llm_provider_env` beside the executor's
`configure_llm_provider_env_vars`), as the child session's scoped
`credential_env`. That travels with the agent's run over the enrolled
guest's QUIC connection, never in `UserData`, which any process in the
instance can read from the instance metadata service. A key read back after
a server restart is taken from the session's vault, as on a relaunch. The
operator's environment is never consulted, no `credential_files` are sent,
and no Extensions are materialized or entitled for the guest. The launch is
refused before the backend asks the cloud launcher for anything when:

- the agent needs a credential (the agents `ah agent start` refuses to
  launch non-interactively on a remote executor without one) and the session
  names no LLM provider;
- the session's provider carries only a placeholder key (on the server's
  host it resolves to the operator's own key);
- the session's key is not in memory and the vault cannot give it;
- the agent takes its key or endpoint only on the command line
  (`--llm-api-key`, or the `--llm-api` endpoint of Muse, Cursor CLI and MiniMax Code),
  which a VM session launch does not carry, or reads no provider endpoint or
  key at all (`agy`, which uses its own login);
- the task requests Extensions.

Each refusal fails the session with a diagnostic naming what is missing.
Not carried yet: per-session launch options (the instance is shaped by
`[cloud.aws]`). Other cloud providers, and a REST server that is not the
daemon (`ah-rest-server`), still fail the route closed with a configuration
error.

### Targets without a session image (NSP7, NSP10)

<!-- cspell:ignore deletekeys genkeytypes pwauth -->

Where a session's starting point reaches the instance is decided by the
target's declaration, not by the adapter's capabilities in general: the
launcher declares, for the account and region it launches in, whether the
target offers reusable images (`TargetDeclaration::reusable_images` in
`ah_named_starting_points::delivery`, [Named Starting
Points](Named-Starting-Points.md#transport-without-images-serves-nsp-areq7)).
`true` takes the image path above. `false` (a region with no session image,
or a provider with no image service) launches a plain base image and
delivers the starting point as a bundle over a `TargetChannel` (a shell as
the instance's administrator and a file copy) once the instance is
reachable; a bundle is large and never travels in `UserData` ([Cloud VM
Bootstrap Wire](Cloud-VM-Bootstrap-Wire.md) §3). A target that declares
neither is refused before anything is launched. A bundle of the Reprobuild
backend is path-locked, so the instance must provide the roots its manifest
records.

The AWS launcher (`ah_named_starting_points::aws_delivery`,
`launch_aws_session`; NSP10) does this as follows.

- **The declaration.** The launcher looks the session image up first
  (`AwsEc2Orchestrator::find_session_image`, [Base image
  lookup](#base-image-lookup)). An explicit `ami-…` image, or a reference
  the lookup matches, declares `reusable_images = true`. A lookup whose
  `DescribeImages` succeeded and matched no image (for any reason it lists:
  no AH image, another channel, only deprecated ones) declares `false`; the
  reasons are kept with the launch. A lookup that failed (a refused or
  failed request, a malformed reference) is an error and declares nothing,
  so a lookup that could not be made never becomes a fallback. The path is
  then whatever `choose_delivery` answers for that declaration.
- **The image path** launches the session image with the session's BI1
  payload, as above. No bundle is made and no plain image is looked up.
- **The plain base image** is declared, not guessed: Canonical's
  (`Owner=099720109477`) Ubuntu 24.04 LTS server image for the launch's
  architecture (`[cloud.aws] architecture`, else `x86_64`), the series the
  session base image template builds from
  (`infra/packer/aws-session-base.pkr.hcl`, `source_ami_filter`).
  `DescribeImages` is filtered by
  `name=ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-<amd64|arm64>-server-*`,
  `architecture`, `state=available`, `root-device-type=ebs` and
  `virtualization-type=hvm`, without `IncludeDeprecated` (so EC2 leaves
  another owner's deprecated images out). The launcher checks each answer
  again (owner, a name of that prefix followed by a release serial
  `YYYYMMDD[.N]`, architecture, state, not deprecated) and launches the
  newest `creationDate`, ties ordered by image id, as Packer's `most_recent`
  does for the template. With none left the launch is refused, listing each
  candidate and why it was passed over.
- **Export first.** The session's delivery bundle is exported before the
  instance is launched, so an export that fails or a backend that cannot
  deliver costs no instance.
- **The channel is SSH as the image's administrator** (`ubuntu`, cloud-init's
  default user on Canonical's images, with passwordless `sudo`). A plain
  image runs no enrollment agent, and SSH is the one service it runs. For
  each launch the launcher mints an ed25519 client key pair and the
  instance's ed25519 **host** key pair, the mechanism a session's local guest
  already uses (the K2c guest-session runtime in [Executor
  Enrollment](Executor-Enrollment.md) §3.1.1: a host key generated before
  boot, injected through cloud-init `ssh_keys` and pinned). The
  `UserData` is a `#cloud-config` document (written as JSON) holding the
  client's public key (`ssh_authorized_keys`, for the default user), the host
  key pair (`ssh_keys`), `ssh_genkeytypes: []` and `ssh_deletekeys: true` (so
  the instance presents that host key and no other), `ssh_pwauth: false` and
  `disable_root: true`; nothing else, in particular no enrollment payload and
  never the bundle. It is in band and refused over 8 KiB before any EC2
  request, as every AWS `UserData` is ([Cloud VM Bootstrap
  Wire](Cloud-VM-Bootstrap-Wire.md) §3); it is about 1 KiB. The launch tags
  the instance and its volumes as every launch does.
- **The host key is pinned, never trusted on first use.** Before the first
  connection the launcher writes the host's public key into a known-hosts
  file of the launch's own, under an alias naming the launch
  (`HostKeyAlias`), and connects with `StrictHostKeyChecking=yes` against
  that file alone; an instance presenting any other key is never talked to.
  The private host key is in the user data, which the instance's processes
  can read from its metadata service and principals of the account can read
  through `DescribeInstanceAttribute`. That reveals no secret beyond the
  launch: the key was minted for this instance alone and is never reused,
  the launcher keeps no copy of it, and whoever can read it already controls
  the instance it identifies. The client's private key never leaves the
  launcher's directory for the launch (readable by its owner only); a
  launch that fails removes it with the pin and the bundle, and a delivered
  launch keeps it, with the pin, for the session's channel until the
  session ends. This is preferred over reading the
  host key fingerprints from `GetConsoleOutput`, which EC2 publishes only
  after boot, late and best-effort, and over trust on first use, which
  would accept whatever answers at the address.
- **Reaching the instance.** The launcher waits (bounded) for
  `DescribeInstances` to report the instance `running` with an address (the
  public IPv4 address, else the private one) and then for the pinned SSH
  connection to work and cloud-init to finish. The instance's SSH port is
  22; the launcher takes it as a parameter, which only the local test that
  stands a VM in for the instance changes.
- **Delivery and ownership.** The bundle is delivered over that channel with
  `deliver` (verified on the executor and on the instance, the roots
  prepared, restored by the bundle's entry). The account that runs the
  session's builds is the administrator, so the channel names it as the
  session account: target preparation gives it the roots it creates (with
  `/nix`) and the staging directory, and the restore runs as it (step 7 of
  [Transport without
  images](Named-Starting-Points.md#transport-without-images-serves-nsp-areq7)),
  so every restored file is `ubuntu`'s as it is written, and the session's
  builds, as `ubuntu`, reuse the delivered cache. The executor's copy of the
  bundle is removed afterwards.
- **A failure after the launch terminates the instance**
  (`TerminateInstances`) and reports the failure with the termination's
  outcome, so no instance is left running for a session that cannot use it.
  A failure before it (the export, the keys, the image lookup, a refused
  `RunInstances`) launched nothing; either way the launch's directory keeps
  no bundle, key or pin.

**The REST routes reach the fallback
([CVA-AREQ3](#cva-areq3-a-session-whose-image-is-absent-falls-back-to-the-plain-base-image-and-a-bundle)).**
The operator decided on 2026-11-22 that the REST `cloud-vm-image` route and
`vm-sessions/launch` must reach this fallback when the session image is
absent, instead of refusing at the lookup ([Base image
lookup](#base-image-lookup)). Both do (NSP10 deliverable 5): the operations
worker's AWS create launches through `start_aws_session`, which takes the
image path when the lookup finds the session image and runs the session on
the plain base instance when it answers that the account and region hold
none ([Running a session on a plain base
instance](#running-a-session-on-a-plain-base-instance-cva-areq3)). Such a
session gets the session runtime and no starting-point bundle, because
neither route can name a starting point (the decision at the end of that
section). The library path (`launch_aws_session`) keeps delivering a named
starting point's bundle.

### Running a session on a plain base instance (CVA-AREQ3)

**Status (2026-11-22): implemented, for sessions that name no starting
point.** `ah_named_starting_points::aws_delivery::launch_aws_plain_session`
runs a session on the plain base instance as this section describes, with
the steps over the channel in `ah_named_starting_points::session_guest`.
`start_aws_session` decides between it and the image path, and the
operations worker's AWS create calls it for both REST routes.
`e2e_nsp10_vm_sessions_launch_falls_back_to_plain_ami` and
`e2e_nsp10_rest_cloud_image_route_falls_back_to_plain_ami` show a local VM,
launched and provisioned that way, enrolling with a local server and
running each route's session. A starting-point bundle on this path waits on
milestone NSP12 (the decision at the end of this section).

A plain base image runs no enrollment agent, so a session launched on one
first needs a way to run its agent there. The design
reuses the enrolled-guest path rather than adding a second agent protocol.
Over the pinned SSH channel, the launcher turns the plain base instance into
what the session image is (the same series, provisioned by the same
scripts). It then hands the instance its BI1 payload through the canonical
transient handoff. From then on the session is an enrolled guest. The
`vm-sessions/launch` handler waits for its enrollment, sends `ExecuteAgent`
over its QUIC connection and records the outcome, exactly as for the image
path.

- **How a launch decides.** The operations worker's AWS create asks the
  session image lookup first (`declare_aws_target`, which wraps
  `find_session_image`). A match, or an explicit `ami-…`, declares
  `reusable_images = true` and takes the image path, unchanged. An answer
  that no image matches declares `false`, and `choose_delivery` then answers
  the bundle path, which runs the rest of this section. A failed lookup stays
  an error: nothing is launched and no fallback is tried. Selection is
  untouched (CVA-AREQ1). The REST route is still reached only by an exact
  selection, its artifact's reference is what the lookup is asked about, and
  `vm-sessions/launch` asks about the image its caller named. The worker
  does this through `start_aws_session`. It checks the BI1 payload against
  the 8 KiB in-band limit before the lookup, so an oversize payload is still
  refused before any EC2 request on either path, and the image path
  launches the image the lookup found (no second `DescribeImages`). The
  worker's reach bound (`wait_for_address`, `wait_for_ssh`) is 240 s. A
  plain base create (that wait, then the provisioning) can run longer than
  the worker's 300 s claim on the operation, so the worker renews the claim
  every third of its TTL while any operation runs
  (`OperationsStore::renew_claim`): a peer replica never re-runs a create a
  live worker is still running ([Durable Execution State and
  HA](Durable-Execution-State-and-HA.md) §4), and a dead worker's claim
  still expires. The launch's work directory is
  `aws-plain-base/<lease id>` beside the daemon's database. The instance's
  SSH port is 22. Only the local test that stands a VM in for the instance
  moves it, with `AH_AWS_PLAIN_BASE_SSH_PORT`, the counterpart of
  `AWS_EC2_ENDPOINT` for the recording endpoint.
- **Refusals stay before the boot.** Everything that refuses a launch today
  still refuses it before any EC2 request. That covers the REST backend's
  credential check (`guest_credentials`, CVA-AREQ2), the server TLS pin, the
  public address and the 8 KiB `UserData` guard. It also covers the
  bundle's export (export first, above). The plain path adds one setting it
  needs before launching anything: the `ah` it installs (next item).
- **Launching.** `launch_plain_base` launches the declared plain base image
  with the per-launch access document as its only `UserData`: the client's
  public key and the host key pair, and no BI1 payload. The instance carries
  the session's lease tags and idempotency token as every session launch
  does. Its `InstanceInitiatedShutdownBehavior` is `terminate`, as for a
  session image, so the in-guest TTL backup still terminates it. The lease,
  the reconciler and the reaper treat it as any session instance.
- **Turning it into a session guest, over the pinned channel.** Once the
  instance is reachable (`wait_for_address`, `wait_for_ssh`, host key pinned,
  as above), the launcher copies and checks (SHA-256 on both ends) the static
  Linux `ah` that the host gives plain instances. A new
  `[cloud.aws] plain-base-ah-binary` setting names it (an absolute path on
  the launcher's host; a launch's own options override it, as for every
  `[cloud.aws]` key). It is the binary the
  session base image template installs as `ah_binary`. Its SHA-256 is taken
  before the launch. After the copy, both the copy on the instance and the
  launcher's file must still have that digest. Otherwise the launch fails
  before any provisioning step and the instance is terminated. The template's
  scripts and unit files are compiled into the launcher from the
  repository, so it cannot run other versions of them. Then the launcher
  runs, as root through `sudo`, the template's own provisioning steps:
  `infra/packer/scripts/install-ah.sh` with `AH_BINARY` set, and
  `packaging/sc27-base-images/ubuntu/install-ah-session-services.sh`. Those
  steps create the `agent` account, the sudoers bridge and the bootstrap and
  enrollment units. `e2e_nsp10_provisioning_script_builds_a_guest_that_enrolls`
  shows that these scripts, run on this plain series, give a guest that
  enrolls and runs a session. A launch without the setting is refused before
  `RunInstances`, naming the setting.
- **The agent CLI: none is installed** (operator decision of 2026-11-24,
  relayed by the manager; amendment awaiting review). The plain path runs
  `install-ah.sh` and the session services, not the session image's
  `install-agents.sh` ([Cloud VM Base Images §3.0, Agent
  CLIs](Cloud-VM-Base-Images.md#agent-clis)), and Canonical's image carries
  none of the agent CLIs Agent Harbor runs. So the fallback serves only
  sessions whose agent is already on the plain base image, or that need no
  agent CLI. A session that needs one needs the session image published to
  its account and region.
  _Current behaviour_ when `ExecuteAgent` names an agent the guest does not
  have, on either path (read from the code, not yet observed on a guest):
  `resolve_agent_binary` finds no `/usr/local/bin/<agent>` and passes the
  bare name, `ah server drop-privs-exec`'s `execvp` fails with `ENOENT`, the
  helper exits 1, and the session fails with
  `agent '<agent>' exited with status 1; PTY output tail:` followed by
  `Error: execvp of '<agent>' failed: "ENOENT: No such file or directory"`.
  The diagnostic names the binary but not that the guest has no such agent
  CLI, and it arrives only after the instance was launched, provisioned and
  enrolled, so the launch's cost is already spent. This is recorded as
  `issues/2026-11-24-a-session-naming-an-agent-its-cloud-guest-lacks-fails-late-with-a-bare-execvp-error.org`
  and not changed here.
  _Possible follow-up, not started:_ install the session's agent during
  provisioning, on both paths, pinned as the image's agents are (for
  example through `reprobuild-llm-agent-packages`). It would need its own
  spec amendment and a human's approval.
- **The starting point.** When the session has a bundle (see the open
  question below), it is delivered next with `deliver`. The channel names the
  account the enrolled agent runs as (`agent`) as the session account, so the
  restored roots belong to it as they are written (step 7 of [Transport
  without
  images](Named-Starting-Points.md#transport-without-images-serves-nsp-areq7)).
- **Handing over the enrollment payload.** The launcher renders the session's
  BI1 payload, the one the image path puts in `UserData`, and writes it to
  `/var/lib/ah/bootstrap.json` (`GUEST_BOOTSTRAP_JSON_PATH`). The write
  arrives on the shell's standard input, never on a command line, and the
  file is created `root:root`, mode `0600`, with one link, as [Cloud VM
  Bootstrap Wire](Cloud-VM-Bootstrap-Wire.md) §4 step 5 requires of a
  transient handoff. It is first written owner-only beside the handoff
  (`/var/lib/ah/.bootstrap.json.handoff`; whatever that path named is
  removed and the file is created exclusively, so a link there is never
  followed, since `/var/lib/ah` belongs to `ah-enroll`), checked to be a
  regular file with one link, made `root:root` `0600`, and only then renamed to the
  handoff path, so the handoff path never names anything else. The
  launcher then starts
  `ah-bootstrap-from-carrier.service`. The oneshot stages the payload into
  the service-owned copy, deletes the handoff and starts the enrollment
  agent, as on a session image. The payload therefore never appears in
  `UserData` or the instance metadata service: the plain path exposes the
  enrollment token less than the image path does. The launch fails unless
  the oneshot consumed the handoff (the file is gone once the unit has
  run); a failed handoff removes both files. Bootstrap Wire §3's AWS note
  states the same: a plain base launch carries no payload in `UserData`,
  and its payload travels over the pinned channel.
- **Running the agent, and the outcome.** From here the plain path is the
  enrolled path, and nothing in the handler differs. It waits for the
  enrollment, marks the session running, sends `ExecuteAgent` and records
  the response (`agent_exited` with the exit code, output and output files)
  on the child VM session. The REST backend returns it as a delegated VM
  session, so the task's session takes the child's outcome, as on the image
  path.
- **Credentials (CVA-AREQ2).** The session's provider key travels where it
  does on the image path: in the child session's scoped `credential_env`,
  over the enrolled guest's QUIC connection, after enrollment. It is never in
  `UserData`, and never on the SSH channel either, which carries only the
  `ah` binary, the provisioning scripts, the bundle and the single-use
  enrollment payload. The in-guest executor holds the key for the agent's
  run only, as it does on a session image.
- **Lifecycle and cleanup.** The SSH client key and the host-key pin live in
  a directory of the launch's own under the daemon's runtime directory
  (`0700`). They are removed once the payload is handed over (the session
  needs no SSH afterwards) and on every failure. Before that, as the last
  step over the channel, the launcher removes its own key from the
  administrator's `authorized_keys`, so the instance no longer authorizes
  a key whose private half was just deleted. The bundle on the executor
  is removed after delivery, as above. Any failure after `RunInstances`
  terminates the instance: no address, no pinned connection, a failed
  provisioning step, a refused delivery or a failed handoff. The launch then
  fails, and the handler fails the session with the reason, as for a create
  the worker refused. Whatever ends the session tears the instance down
  through the outbox, as for a session image (`finalize_terminal_vm_session_launch`):
  an agent exit, a stop, an enrollment that does not happen before the
  bootstrap token expires, or the lease deadline.

**What the fallback delivers for a REST session (manager decision
2026-11-22, option A).** The
library fallback (`launch_aws_session`) delivers a named starting point's
delivery bundle: `SessionDelivery::for_session` takes a `Publication` and a
`PreparedSession`, and the publication's backend must deliver. The two REST
routes have no such thing:

- No server or CLI path binds a REST task or a VM session to a named
  starting point. Nothing outside tests calls `Preparer::start_session`, and
  [the REST surface](Named-Starting-Points.md#command-line-and-rest--nsp1)
  of named starting points has read endpoints only.
- A `cloud-vm-image` artifact is an AMI: its content has no bundle form, and
  the artifact records no named starting point it was made from.
- The daemon registers no backend that can deliver. The shipped backends
  answer `delivery-unsupported`. Only `ah_reprobuild_cache` delivers, and a
  program that composes Agent Harbor with Reprobuild has to register it
  (NSP-AREQ3, [Selecting a
  backend](Named-Starting-Points.md#selecting-a-backend--nsp8)).

So, of CVA-AREQ3's "the plain base image and a bundle", a REST session gets
the plain base image and the session runtime, and **a starting-point bundle
only where the session names a starting point, which no REST route can
express today**. That is what the session image gives such a session as
well: the session base image holds no starting point either.

- **Reach.** `vm-sessions/launch` naming `default` or `agent-harbor-base-…`,
  and a REST task whose exactly selected `cloud-vm-image` artifact names
  such a reference, take the fallback when the account and region hold no
  session image.
- **No silent degradation.** An artifact whose reference is its own
  `ami-…` (an image that may hold a starting point) is launched as it is and
  never falls back: running its task without the starting point would
  degrade it silently. A reference that is neither an `ami-…` nor a session
  base image reference is refused at the lookup, as before.
- **Unchanged.** CVA-AREQ1 (selection) and CVA-AREQ2 (credentials, refused
  before any EC2 request) hold as designed above.

Binding REST sessions to named starting points, registering a delivering
backend in the daemon and delivering that starting point's bundle on this
path (option B) is milestone NSP12 of [the Named Starting Points
campaign](../milestones/2026-11-13-Named-Starting-Points.milestones.org). It
adds REST surface and a backend composition that no requirement specifies
yet, so it needs its own specification, approved by a human, before any code.

## Image management

Each platform has its own image distribution path. The campaign ships
official base images for each target — see Phase 4 milestones.

| Platform     | Image format                                           | Distribution                                       |
| ------------ | ------------------------------------------------------ | -------------------------------------------------- |
| AWS          | AMI                                                    | AWS Marketplace (paid) or community AMI            |
| GCP          | Compute Image                                          | GCP Marketplace                                    |
| Azure        | Managed Image                                          | Azure Marketplace                                  |
| Oracle       | OCI Image                                              | OCI Marketplace                                    |
| Hetzner      | Snapshot/Image                                         | API only (no marketplace)                          |
| OVH          | Snapshot                                               | OVH Marketplace (limited)                          |
| DigitalOcean | Snapshot                                               | Marketplace (limited; mostly API)                  |
| Kubernetes   | OCI container (KubeVirt VirtualMachineInstance) or PVC | Container registry (ghcr.io/agent-harbor/k8s-vm-…) |
| Nomad        | Raw image / OCI                                        | HTTP/S3-hosted artifact                            |
| OpenStack    | Glance image                                           | Project-local Glance                               |

## Testing strategy

| Category                             | Approach                                                                                                                                                                                                                                                                     |
| ------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Local clouds (K8s, Nomad, OpenStack) | **Real integration tests** in Incus containers. Each platform gets an Incus profile that spins up a single-node cluster; tests run against it. Slow but high-confidence. Phase 1 milestone CV12 covers the Incus harness.                                                    |
| Public clouds                        | **Mocks** — research in CV11. Candidates: LocalStack (AWS), moto (boto3 mocks), gcloud emulators, custom fixtures. Mocks verify the adapter's protocol contract; real-cloud smoke tests run under a separate `--real-cloud` test flag against the maintainer's own accounts. |
| Adapter contract                     | The shared `crates/ah-cloud-adapter-proto/` crate exports a `protocol_contract_test_battery()` helper that any adapter must pass.                                                                                                                                            |
| Crash-recovery                       | Kill the daemon mid-provision; restart; assert the orphan VM gets reaped within N seconds. Applies symmetrically to local VMs (M14 fixes the orphan-Tart-VM issue).                                                                                                          |

## Milestone tracker

See [Cloud-VM-Adapters.status.md](../milestones/Cloud-VM-Adapters.status.md).

Milestones are numbered **CV1–CVn** (Cloud-VM-N) so they don't
collide with the Dev-VM-Sessions M1–M7 numbering. They run in three
phases:

- **Phase 1 — Research (CV1–CV12)**: collect ecosystem docs + mocking
  options + Incus integration patterns. One sub-agent per platform.
- **Phase 2 — Design (CV13–CV15)**: finalize the adapter protocol,
  the lifecycle-persistence model (covers local + cloud VMs), and the
  base-image distribution conventions.
- **Phase 3 — Per-adapter implementation (CV16+)**: each adapter is
  its own subcampaign with: spec → impl → tests → image-build recipe
  → published image → integration verification.

## See also

- [Dev-VM-Sessions.md](Dev-VM-Sessions.md) — local-VM host-daemon
  model that cloud VMs extend.
- [Auto-Daemonization.md](Auto-Daemonization.md) — the daemon
  lifecycle that hosts the `VmLifecycleManager`.
- [State-Persistence.md](State-Persistence.md) — where the
  VM-lifecycle SQLite tables live.
- [`crates/ah-vm/`](../crates/ah-vm/) — local `VmOrchestrator`
  backends; cloud adapters do NOT implement this trait directly but
  share its abstractions through a wrapper.
- [`metacraft/ah-vm-image-templates/`](https://github.com/agent-harbor/ah-vm-image-templates) —
  local image templates; cloud image recipes (Packer/cloud-native)
  live here too.
