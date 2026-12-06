# AH CLI: The AWS Account (`ah cloud aws`)

[← Back to CLI Overview](README.md)

---

`ah cloud aws` is about the AWS account `ah` launches session VMs on; its
contract is [Cloud-VM-AWS-Account-Contract.md](../Cloud-VM-AWS-Account-Contract.md).
The other `ah cloud` commands drive Claude Code for web cloud sessions
([Claude-Code-Web.md](../3rd-Party-Agents/Claude-Code-Web.md) § Commands).

`ah cloud aws doctor` checks the account against the contract (AWC-AREQ6) and
stores the result the launch gate reads; the contract's "The doctor" section
records its checks. The inspection and clean-up tools (AWC-AREQ5 "Audit" and
AWC-AREQ7): `ah cloud aws audit` lists what `ah` has in the account and what
its local run ledgers still hold open; `ah cloud aws reap` deletes it. The
rules they apply are the account reaper's (L3), so the CLI and the reaper
agree on what is expired and in which order it goes; the contract's "Audit
and reap" section records them. All three have a JSON mode (the global
`--json`).

The adapter is built as a launch builds it: the host's own `[cloud.aws]`
configuration (system, user and environment layers, never a workspace's;
[Configuration.md](../Configuration.md)) and its credential source
(`[cloud.aws.credential]`, else the vault's `aws-provisioner` credential, else
the labelled legacy chain). `AWS_EC2_ENDPOINT` points it at a stand-in EC2, as
for launches.

## ah cloud aws doctor

```text
ah cloud aws doctor [--canary] [--json]

DESCRIPTION
  Check the AWS account the host launches on against the contract
  (AWC-AREQ6): one read-only check per requirement, each pass, fail or
  not-applicable, naming the identity it ran as (the operator's own, from
  the default chain, or the host's provisioner session) and whether its
  answers came from AWS (live) or from endpoint overrides (recorded), with
  the bound of AWC-AREQ5. The result is stored in
  <state>/cloud/aws/doctor/last-result.json, which the launch gate reads
  before every real AWS launch.

OPTIONS
  --canary   Also launch the canary: the first type of
             [cloud.aws.limits] instance-types with a 15-minute deadline and
             every layer of a contract launch (the guest's dead-man
             included), then tear it down and verify nothing remains. Runs
             only when every other check passed. Costs cents.
  --json     Print the report as JSON (the stored document).
```

The checks, the two identities, the report's JSON schema, which answers are
`live` and which `recorded`, the canary and the launch gate are specified in
the contract's ["The doctor"](../Cloud-VM-AWS-Account-Contract.md#the-doctor).
The `managed-images` check lists the account's managed images and snapshots
with `audit`'s listing and judges them by its expiry rule, with
`reaper.period` plus `reaper.grace` as the grace. The parameters it reads are
`[cloud.aws.reaper]`, `[cloud.aws.budget]`, `[cloud.aws.boundary]` and
`[cloud.aws.doctor]` ([Configuration.md](../Configuration.md)).

### The launch gate's override

`ah agent start --vm-orchestrator aws-ec2 --aws-doctor-override <NAME>[,<NAME>…]`
admits that command's one AWS launch past the gate when the names cover every
reason the gate gives (`missing`, `unreadable`, `stale`, `config-changed`,
`recorded`, or a failed check's id). It is recorded in
`<state>/cloud/aws/doctor/overrides.jsonl` and never admits a second launch.
A daemon launch (REST, operations worker) takes no override.

## ah cloud aws audit

```text
ah cloud aws audit [--grace <DURATION>] [--json]

DESCRIPTION
  Lists every resource tagged <prefix>managed=true in every region of
  [cloud.aws.limits] regions, whatever its age and run, of every kind:
  instances (not terminated), addresses, images (Owner=self), snapshots
  (Owner=self), volumes, network interfaces, security groups and key pairs.
  Each is marked against its effective deadline:

    live          before the deadline
    within-grace  past the deadline, not past the grace
    expired       past the deadline plus the grace: reap --all-expired
                  deletes it
    unreapable    no valid deadline tag and no creation time to cap it

  Then every run ledger (<state>/cloud/aws/ledger/<run>.jsonl) that holds an
  entry open (created, not in the closed list) or has a torn line, with each
  open entry and whether the account still holds it.

  Read-only: describe calls and file reads.

OPTIONS
  --grace <DURATION>   How long after its deadline a resource counts as
                       expired (the contract's reaper.grace). Seconds, or
                       <n>s, <n>m, <n>h; 0 for none. Default: 5m.
```

## ah cloud aws reap

```text
ah cloud aws reap (--run <RUN> | --all-expired) [--grace <DURATION>]
                  [--termination-wait <DURATION>] [--json]

DESCRIPTION
  Deletes managed resources:

    --all-expired  every managed resource whose expiry is "expired" (as
                   audit reports it), of every run
    --run <RUN>    every managed resource tagged <prefix>run=<RUN>, whatever
                   its deadline: the run's teardown (AWC-AREQ5 L1) retried by
                   hand, for a session that ended and left something behind

  Instances are terminated first and waited for (at most
  --termination-wait), then addresses (disassociated, then released), images
  (deregistered), snapshots, volumes, network interfaces, security groups
  and key pairs are deleted, in that order. Each delete is made through a
  session narrowed to the resource's own run, so a reap can do nothing a
  launch of that run could not. A resource with no run tag is reported as
  unreapable and left to the account's reaper (L3).

  Before the first delete in a region, the reap prints to stderr what it
  will delete there, one line per resource with its expiry and effective
  deadline (stdout keeps the one report, also under --json):

    reap --run lease-0f3a: will delete 2 resources in us-east-1:
      will delete volume vol-0abc run=lease-0f3a expiry=live deadline=2026-12-05T14:00:00Z
      will delete security-group sg-0abc run=lease-0f3a expiry=live deadline=2026-12-05T14:00:00Z

  --run deletes resources whose deadline has not come: it is an explicit
  operator command (the manager's decision of 2026-12-05), and the plan and
  each outcome's expiry show which ones were not yet due.

  Each removal is closed in its run's ledger with the layer "reap", or
  recorded there as teardown-failed, when the ledger holds the resource open.

OPTIONS
  --run <RUN>                   One run's resources.
  --all-expired                 Every expired resource.
  --grace <DURATION>            As for audit (used by --all-expired). There
                                is no configuration key for it yet.
  --termination-wait <DURATION> The longest wait for terminated instances
                                before what they held is deleted; what is
                                still held after it is deferred. Default: 5m.
```

Exactly one of `--run` and `--all-expired` is required.

## Outcomes

Each resource a reap chose ends in one of:

| Result     | Meaning                                                                                                                                           |
| ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `deleted`  | The delete call succeeded (an instance: its termination was accepted).                                                                            |
| `gone`     | AWS no longer knows it (a `*.NotFound` code).                                                                                                     |
| `deferred` | A dependency still holds it (`DependencyViolation`, `VolumeInUse`, `InvalidSnapshot.InUse`, …, or an instance shutting down). Run the reap again. |
| `failed`   | Any other error.                                                                                                                                  |

`gone` closes the ledger entry like `deleted`; `deferred` and `failed` record
`teardown-failed`.

## JSON documents

`audit --json` prints one document:

```json
{
  "now": "2026-12-05T12:00:00Z",
  "regions": ["us-east-1"],
  "tag_prefix": "ah:",
  "grace_secs": 300,
  "max_deadline_secs": 14400,
  "resources": [
    {
      "kind": "instance",
      "id": "i-0abc",
      "region": "us-east-1",
      "run": "lease-0f3a",
      "session": "sess-71",
      "deadline": "2026-12-05T10:00:00Z",
      "created_at": "2026-12-05T09:00:00Z",
      "effective_deadline": "2026-12-05T10:00:00Z",
      "expiry": "expired",
      "reason": "expired: the deadline is its deadline tag",
      "state": "running",
      "ledger": "open"
    }
  ],
  "expired": 1,
  "ledger_dir": "/home/u/.local/state/agent-harbor/cloud/aws/ledger",
  "ledgers": [
    {
      "run": "lease-0f3a",
      "file": ".../lease-0f3a.jsonl",
      "skipped_lines": 0,
      "open": [
        {
          "kind": "instance",
          "id": "i-0abc",
          "region": "us-east-1",
          "at": "2026-12-05T09:00:00Z",
          "call": "RunInstances",
          "exists": true
        }
      ]
    }
  ],
  "errors": []
}
```

- `resources` are in the delete order, then by region and id. `run`,
  `session`, `deadline` (the tag as it is), `created_at`, `effective_deadline`,
  `state` (instances) and `ledger` (`open` or `closed`; absent when no ledger
  names the resource, as for an image's snapshots) are left out when unknown.
- `ledgers[].open[].exists` is `true` or `false` for an entry in a region the
  audit described, and `null` otherwise (outside the allowed regions, or a
  failed describe). `ledgers[].error` names a ledger that could not be read.
- `errors[]` is `{"region", "kind", "error"}`: a region whose describe of
  `kind` failed (nothing of that region is listed), or `kind` `ledger` with
  an empty region.

`reap --json` prints one document:

```json
{
  "layer": "reap",
  "now": "2026-12-05T12:00:00Z",
  "scope": "all-expired",
  "regions": ["us-east-1"],
  "grace_secs": 300,
  "max_deadline_secs": 14400,
  "deleted": [
    {
      "kind": "security-group",
      "id": "sg-0abc",
      "region": "us-east-1",
      "run": "lease-0f3a",
      "call": "DeleteSecurityGroup",
      "result": "deleted",
      "expiry": "expired",
      "effective_deadline": "2026-12-05T10:00:00Z",
      "ledger": "closed"
    }
  ],
  "gone": [],
  "deferred": [],
  "failed": [],
  "kept": [],
  "unreapable": [],
  "errors": []
}
```

- `scope` is `all-expired` or `run`; `run` is present with `--run`.
- `deleted`, `gone`, `deferred` and `failed` hold outcomes: `call` is the
  delete call made (empty for an instance already shutting down), `expiry`
  whether the resource was due when chosen (`live` or `within-grace` only
  under `--run`), `effective_deadline` the deadline it was judged against
  (left out for an unreapable resource `--run` chose), `detail` the error code or
  message (left out when deleted), and `ledger` what was appended to the
  run's ledger (`closed` or `teardown-failed`; left out when the ledger does
  not hold the resource open).
- `kept` (managed, not due; `--all-expired` only) and `unreapable` hold
  resources in the audit's form, without `ledger`.

Without `--json` audit and reap print one line per resource or outcome and a
summary line.

## Exit codes

| Code | Meaning                                                                                                                                                                 |
| ---- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 0    | Done: every region and ledger read and, for a reap, no delete failed (deferred deletes do not count); for the doctor, every check passed and its result was stored.     |
| 1    | The doctor printed its report and a check failed (`aws_doctor_failed`).                                                                                                 |
| 2    | Usage (for `reap`, neither or both of `--run` and `--all-expired`).                                                                                                     |
| 5    | Nothing could start: the configuration or the credential source (`{"error": {"code": "aws", …}}` under `--json`).                                                       |
| 14   | The report was printed, but a region or a ledger could not be read, a delete failed, or the doctor's result could not be stored for the launch gate (`aws_incomplete`). |
