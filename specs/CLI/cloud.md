# AH CLI: Cloud AWS Account

[← Back to CLI Overview](README.md)

---

## The AWS account (`ah cloud aws ...`)

`ah cloud aws` is about the AWS account `ah` launches session VMs on; its
contract is [Cloud-VM-AWS-Account-Contract.md](../Cloud-VM-AWS-Account-Contract.md).
The other `ah cloud` commands drive Claude Code for web cloud sessions
([Claude-Code-Web.md](../3rd-Party-Agents/Claude-Code-Web.md) § Commands).

### ah cloud aws doctor

```text
ah cloud aws doctor [--json] [--canary]

DESCRIPTION
  Check the AWS account the host launches on against the contract
  (AWC-AREQ6): one read-only check per requirement, each pass, fail or
  not-applicable, with the bound of AWC-AREQ5. The result is stored in
  <state>/cloud/aws/doctor/last-result.json, which the launch gate reads
  before every real AWS launch.

OPTIONS
  --json     Print the report as JSON (the stored document).
  --canary   Also launch the canary: the first type of
             [cloud.aws.limits] instance-types with a 15-minute deadline and
             every layer of a contract launch (the guest's dead-man
             included), then tear it down and verify nothing remains. Runs
             only when every other check passed. Costs cents.

EXIT STATUS
  0  every check passed (not-applicable counts as passing)
  1  a check failed
  2  the doctor could not run (invalid configuration, no AWS identity) or
     its result could not be stored
```

The checks, the two identities the doctor uses, the report's JSON schema,
which answers are `live` and which `recorded`, the canary and the launch gate
are specified in the contract's
["The doctor"](../Cloud-VM-AWS-Account-Contract.md#the-doctor). The
parameters it reads are `[cloud.aws.reaper]`, `[cloud.aws.budget]`,
`[cloud.aws.boundary]` and `[cloud.aws.doctor]`
([Configuration.md](../Configuration.md)).

### The launch gate's override

`ah agent start --vm-orchestrator aws-ec2 --aws-doctor-override <NAME>[,<NAME>…]`
admits that command's one AWS launch past the gate when the names cover every
reason the gate gives (`missing`, `unreadable`, `stale`, `config-changed`,
`recorded`, or a failed check's id). It is recorded in
`<state>/cloud/aws/doctor/overrides.jsonl` and never admits a second launch.
