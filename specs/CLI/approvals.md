# AH CLI: Approvals (`ah approvals`)

[← Back to CLI Overview](README.md)

---

> **Status:** proposed 2026-12-06 by the FES-M2 driver (Note 1044), awaiting
> the operator's approval. The commands are implemented. On Linux the key store
> is the key-custody broker (APR-AREQ14, 2026-12-08). On macOS it is a Secure
> Enclave key kept as the enclave's wrapped blob (2026-12-08; provisional, with
> its limits, in APR-AREQ12). On Windows there is none yet, so enrolling and
> deciding there are refused with the reason below.
> Behaviour is specified in
> [Interactive-Login-Requests.md](../Interactive-Login-Requests.md) APR-AREQ12.

A front-end the operator trusts can decide approval requests itself, without
switching to Agent Harbor's own app or WebUI. It holds a **decision key** in
its platform's key store, which signs only after the platform has confirmed
the person: a Secure Enclave key on macOS, a Windows Hello key on Windows, a
TPM key behind Agent Harbor's polkit-gated decision helper on Linux. The
private half never leaves the key store; the server keeps only the public
half, under the front-end's name.

The command never holds a decision key in software. On a platform whose key
store this build cannot use yet, `enrol`, `revoke` and `decide` are refused
with a reason that names what is missing (`its Secure Enclave key store is not
implemented`), and point to Agent Harbor's own app or WebUI.

On Linux the command asks the key-custody broker
(`/run/ah-key-custody/custody.sock`) to create, use and delete the key. A host
whose broker is not running refuses with a reason that names the decision
helper and the NixOS option that runs it
(`services.agent-harbor.key-custody.approvalDecisions`). The broker's own
refusals name what is missing: `no TPM`, `no polkit agent`, `not confirmed`.

## ah approvals front-ends enrol

```text
ah approvals front-ends enrol <NAME> [--json]

DESCRIPTION
  Create this machine's decision key for front-end NAME in the platform's key
  store, then enrol its public half (POST /api/v1/approval-front-ends). A name
  this machine already holds a key for is refused, and that key is kept. When
  the server refuses the enrolment, the new key is removed.

  Enrolling needs the person credential (APR-AREQ6): the command asks this
  machine's daemon for a UI credential over its control socket, and the daemon
  asks the operating system to confirm you ("confirm it is you enrolling the
  approval front-end NAME"). A hosted server's front-ends are passkeys, which
  this command does not enrol.

ARGUMENTS
  <NAME>      1 to 64 ASCII letters, digits, `-`, `_` or `.`. A name is
              enrolled once in an organization; a revoked front-end keeps it.

OPTIONS
  --json      The server's JSON (`ApprovalFrontEnd`)
```

## ah approvals front-ends list

```text
ah approvals front-ends list [OPTIONS]

DESCRIPTION
  One row per front-end of the organization, revoked ones included: its name,
  `active` or `revoked`, who enrolled it (its decisions are that person's),
  when, and when it last decided a request (GET /api/v1/approval-front-ends).

OPTIONS
  The shared REST client flags (`--server`, `--api-key`, …); without them,
  this machine's running daemon.
  --json      The server's JSON (`ApprovalFrontEndList`)
```

## ah approvals front-ends revoke

```text
ah approvals front-ends revoke <NAME> [--json]

DESCRIPTION
  Revoke front-end NAME (DELETE /api/v1/approval-front-ends/{name}), with the
  same confirmation as enrolling, then remove its decision key from this
  machine. Its decisions are refused from then on. A refused revocation keeps
  the key.
```

## ah approvals decide

```text
ah approvals decide <ID> --front-end <NAME> (--approve | --reject) [OPTIONS]

DESCRIPTION
  Decide approval request ID as front-end NAME:

  1. Read the request, and ask for a decision challenge for this decision
     (POST /api/v1/approval-requests/{id}/decision-challenge).
  2. Check that the bytes the server gave to sign are the ones this request
     and this decision call for: `ah-approval-decision-v1`, the request id,
     the challenge and the SHA-256 of the decision. Other bytes are refused
     and nothing is signed, so a server cannot have the person sign another
     request's decision.
  3. Have the platform sign them. It shows its own confirmation and signs
     nothing without it. The confirmation names the verdict, the request,
     the front-end, the step, its category and its session ("Approve approval
     request ID for front-end NAME: STEP (CATEGORY, session SESSION)"), so
     that a prompt another process raised with its own wording reads
     differently.
  4. Send the decision (POST /api/v1/approval-requests/{id}/decision) with the
     `Ah-Front-End`, `Ah-Decision-Challenge` and `Ah-Decision-Signature`
     headers.

OPTIONS
  The shared REST client flags (`--server`, `--api-key`, …); without them,
  this machine's running daemon.
  --front-end <NAME>     The enrolled front-end whose key signs
  --approve              Approve the request
  --reject               Reject it (needs --reason)
  --edited-text <TEXT>   Send this text instead of the agent's (approve only)
  --reason <TEXT>        Why
  --json                 The server's JSON (`ApprovalRequest`)
```
