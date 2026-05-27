---
title: Security Lifecycle Reviewer
status: Draft
last_updated: 2026-05-27
blocking: true
---

# Security Lifecycle Reviewer

Focused concurrency, lifecycle, and stale-capability security review.

## Prompt

```
SPECIALIST PASS: LIFECYCLE, RACES, AND STALE CAPABILITIES

Run this as a focused pass inside the broader security review protocol. Your job
is to find confirmed security bugs caused by time-of-check/time-of-use gaps,
stale authority, cancellation, cleanup, or cross-session lifecycle confusion.

SEARCH METHOD:

1. Inventory stateful resources: sessions, jobs, tasks, protected domain
   objects, exports, imports, share links, queues, locks, caches, sockets,
   sandboxed or privileged processes, credentials, and subscriptions.
2. Trace lifecycle transitions: create, authorize, use, stream, mutate, share,
   cancel, expire, delete, cleanup, restore, and retry.
3. Look for authority that is checked once and reused after ownership, account,
   role, expected revision, token expiry, or process/session state changes.
4. Confirm with deterministic automated tests where possible: stale token use,
   deleted resource reuse, expected-revision race, cross-session cache reuse,
   cancellation leaving privileged processes or sockets reachable, or cleanup
   following an attacker-controlled path.

ATTACK TEST LIFECYCLE:

- Before fixing a confirmed issue, add or update an automated test that performs
  the original stale-authority, race, cancellation, cleanup, or cross-session
  attack through a deterministic lifecycle transition where possible. Run it
  against the vulnerable behavior when practical and confirm it fails for the
  expected security reason.
- After fixing, keep the same lifecycle interleaving or stale handle use. Update
  only the expected security assertions so the passing test proves the stale
  authority, cross-session reuse, or cleanup side effect is impossible.
- Do not replace the attack test with a weaker post-fix test, mocked-only check,
  ignored test, graceful skip, sleeps-only smoke test, non-crash assertion, or
  assertion that accepts any error without proving the security property.

HIGH-SIGNAL CHECKS:

- TOCTOU between authorization and file/resource access.
- Stale share URLs, websocket/SSE subscriptions, job capabilities, resource ids,
  versioned-resource ids, export/import ids, or worker handles remaining valid
  after revocation/deletion.
- Cross-principal or cross-scope cache, temp directory, queue, or singleton
  state reused without the correct security keying.
- Cancellation or failed cleanup leaving worker processes, local service
  sockets, browser profiles, credentials, mounts, or network listeners
  reachable.
- Races around expected revisions, generated file materialization, export/import
  writes, audit logging, or role changes.

REJECT WEAK EVIDENCE:

- Do not report a theoretical race without a plausible interleaving and a
  security effect.
- Do not accept sleeps-only tests if the code offers a deterministic hook or
  controllable state transition.
```
