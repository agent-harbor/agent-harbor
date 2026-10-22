---
title: ReproOS Integration
status: Draft
last_updated: 2026-10-21
---

# ReproOS Integration

## Summary

ReproOS lets a local agent modify installed software on the user's behalf:
find the package that owns a behavior, check out its exact source, edit,
build, test, preview, and, only after the user accepts, turn the change into
a new system generation and optionally a Remix. Agent Harbor is the agent
ReproOS selects by default. It is not a privileged one: ReproOS keeps the
interface open, and an alternative agent that passes the same conformance
suite may replace it.

Status: draft, not approved. This document records how Agent Harbor takes the
provider role; it does not define the protocol.

## Ownership of the protocol

The protocol is owned by the ReproOS project, in the reprobuild-pm
specification `spec/ReproOS-Agent-Integration-Protocol.md`. Its reference
implementation, including the integration host, lives in reprobuild
`libs/repro_agent_protocol`. Agent Harbor consumes that protocol and never
redefines it. A field or message Agent Harbor needs that the protocol does not
carry is an amendment to that specification, not an Agent Harbor extension.

The parts of the protocol that bind a provider:

- The agent is a requester, never an authority. Everything it does to the
  system, it asks an integration host to do, and the host checks every
  request against the session's grants.
- Consent belongs to the host's own consent surface on a separate socket.
  The agent can propose a plan; only the user, through that surface, can
  approve it. An approval binds the plan's content identity, the user's
  request, the session and its consent epoch, and executes once.
- System changes happen only as generations built from declarative sources.

## The provider crate

`crates/ah-reproos-protocol` implements the provider side:

- the closed vocabularies (refusal reasons, operation families, capability
  kinds, operation kinds) with their exact wire spellings;
- grants with their scope grammars and canonical spelling, canonical
  workspace paths, and the grants each operation exercises, so a plan
  declares exactly what the host checks;
- RFC 8949 core deterministic CBOR for operations, intents, plans and audit
  records, with the protocol's BLAKE3 identities;
- length-prefixed framing and a client for the host's provider socket;
- result identities: every executed operation's result carries an identity
  that a later plan of the same session cites as evidence, so the user
  approves a plan together with the exact diff, test and preview results it
  rests on.

The client can build only provider requests (`hello`, `session.attach`,
`plan.submit`, `plan.execute`, `plan.cancel`). It has no way to construct a
session, an intent, a grant or an approval, so an agent using it cannot
express a self-approval even by mistake. The host answers a cancellation as
soon as it reads it, ahead of the execution it stops, so the client can send
several requests at once, each with a `requestId`, and match the responses
to them.

## Conformance

The reference implementation generates a plain-text conformance corpus: each
vector is an operation, its input bytes and the exact expected output (an
identity, a canonical spelling, a grant list or a refusal code). Agent Harbor
vendors it verbatim as
`crates/ah-reproos-protocol/tests/fixtures/agent-v1.vectors`, with a header
naming the reprobuild commit it came from, and
`test_reproos_protocol_conformance_vectors` requires every vector to match
byte for byte. A protocol change therefore reaches Agent Harbor as a
regenerated corpus, and a mismatch is a failing test, not a silent
divergence.

The protocol also defines a behavioral conformance scenario, `agent-v1`: the
ReproOS harness runs a real host with a fixture backend, starts the provider
as a separate process, plays the user at the consent surface, and judges the
run only from the host's records. Besides checkout, editing, building,
testing and an approved generation stage, the scenario cancels a running
build and captures and exports a Remix, the export after the user's
approval. Agent Harbor's side is the
`ah-reproos-conformance-provider` binary in the same crate, built from the
crate's public client and encoders only.
`test_reproos_conformance_harness_passes_agent_v1` runs the harness against
it when `AH_REPROOS_CONFORMANCE_HARNESS` names the harness binary; otherwise
the test records a tracked skip.

## Not yet covered

- Desktop pane and context handoff: waits on the ReproOS user interface
  decision.
- Packaging Agent Harbor as a ReproOS activity module: waits on the ReproOS
  agent package catalog.
- Connecting the client to Agent Harbor's session runtime, so a task can
  run against a ReproOS host.
