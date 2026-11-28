# AH CLI: Capabilities (`ah capabilities`)

[← Back to CLI Overview](README.md)

---

> **Status:** ✓ Implemented (2026-11-24, Agent-Driven Acquisition Gaps AQ11).
> Behaviour is specified in
> [Interactive-Login-Requests.md](../Interactive-Login-Requests.md) APR-AREQ7 to
> APR-AREQ11; the server side is
> [REST-Service/API.md](../REST-Service/API.md#capability-policy-apr-areq7-to-apr-areq11).

Every step an agent or a trigger asks Agent Harbor to take outside it has one
capability, and the workspace's **capability policy** gives each one an effect:
`unattended`, `approval` or `denied`. These commands read the registry of
capabilities, the policy, and who settled each approval request. They only
read: no command changes a policy. A change needs the person credential of
APR-AREQ6 and a review of every effect it changes, which the WebUI page
(Settings → Capability policy) asks for; each command that shows a policy ends
by pointing there.

Every command takes the shared REST client flags (`--server`, `--api-key`, …)
and, without them, talks to this machine's running daemon.

## ah capabilities list

```text
ah capabilities list [OPTIONS]

DESCRIPTION
  One row per capability of the registry: its name (with the capability it
  refines after `<`), family, class, bundle, default cancel window and the limit
  fields that apply. With --workspace, each operation's effect in the `session`
  (and, for a capability with a trigger operation, `trigger`) context and where
  it came from, one line per tier where the capability has tiers.

OPTIONS
  --family <FAMILY>          Only this family (`step`, or a connector family)
  --class <CLASS>            Only this class (read, local, draft, record,
                             outward, spend, binding)
  --workspace <ID>           Resolve the effects under this workspace's policy
                             (`ws_<ULID>`, or `default` for the tenant default)
  --json                     The server's JSON (`CapabilitySummary` array)
```

## ah capabilities policy show

```text
ah capabilities policy show [OPTIONS]

DESCRIPTION
  The policy's revision, its preset, its entries (with their limits and cancel
  windows, and "no limits" for an uncapped unattended entry), the workspace
  defaults, the organization cap, and each capability's effect with its source.
  A workspace with no policy of its own is shown as using the tenant default.
  Ends with where a policy is changed (the WebUI).

OPTIONS
  --scope <SCOPE>            `workspace` (default) or `org` (the organization's
                             cap)
  --workspace <ID>           The workspace (`ws_<ULID>`); absent: the tenant
                             default
  --json                     The server's JSON: the policy and the effects
```

## ah capabilities requests

```text
ah capabilities requests [OPTIONS]

DESCRIPTION
  One row per approval request: id, status, category, who settled it and the
  step. Who settled it is `person`, `grant:<id>` or `policy:<id>@<revision>`; a
  step settled by a grant or the policy and still in its cancel window shows
  when it runs and that it can be cancelled.

OPTIONS
  --session <ID>             Only this session's requests
  --status <STATUS>          Only requests in this status (Pending, Completed,
                             Expired, Withdrawn)
  --json                     The server's JSON (`ApprovalRequestList`)
```
