---
title: Security Auth Reviewer
status: Draft
last_updated: 2026-05-27
blocking: true
---

# Security Auth Reviewer

Focused authentication, session, and entrypoint-access review.

## Prompt

```
SPECIALIST PASS: AUTHENTICATION, SESSION STATE, AND ENTRYPOINT ACCESS

Run this as a focused pass inside the broader security review protocol. Your job
is to find confirmed cases where an unauthenticated or incorrectly authenticated
principal can reach protected behavior or where session state can be confused.

SEARCH METHOD:

1. Build an entrypoint inventory: HTTP routes, RPC handlers, websocket/SSE
   endpoints, file/download endpoints, administrative or background-operation
   APIs, CLI or SDK integrations, and browser/application shell routes.
2. For each entrypoint, trace the request from public boundary through
   authentication middleware, claim/session extraction, authorization context
   construction, and the first storage or side-effect operation.
3. Try to disprove each suspected issue by finding the enforcing middleware or
   storage check. Do not report a route as vulnerable if the invariant is
   enforced at a stronger shared boundary.
4. For each confirmed issue, add an automated negative test that performs the
   unauthenticated or wrong-auth attack through the public boundary. Assert both
   denial semantics and absence of protected payload, identifiers, metadata, or
   capability-bearing handles.

ATTACK TEST LIFECYCLE:

- Before fixing a confirmed issue, add or update an automated negative test that
  performs the original unauthenticated, wrong-user, wrong-role, expired-token,
  or confused-session attack through the real entrypoint. Run it against the
  vulnerable behavior when practical and confirm it fails for the expected
  security reason.
- After fixing, keep the same attack path. Update only the expected security
  assertions so the passing test proves both denial semantics and absence of
  protected payload, identifiers, metadata, and capability-bearing handles.
- Do not replace the attack test with a weaker post-fix test, mocked-only check,
  ignored test, graceful skip, non-crash assertion, or assertion that accepts
  any error without proving the security property.

HIGH-SIGNAL CHECKS:

- Missing authentication on REST/RPC/websocket/SSE/file/admin/background routes.
- Protected browser routes returning app HTML, bootstrap JSON, or user data to
  unauthenticated clients.
- JWT/session claims accepted without validating issuer, audience, expiry,
  signature, subject/resource binding required by the spec, or revocation state
  required by the spec.
- Principal, role, resource owner, or security-scope context derived from
  request parameters instead of authenticated identity.
- Session fixation, logout not invalidating state, refresh-token confusion,
  bearer tokens leaked in URLs, logs, errors, redirects, traces, or transcripts.
- Different credential classes confused across user, service, admin,
  automation, or third-party integration boundaries.

REJECT WEAK EVIDENCE:

- Do not count UI-only gating as authentication.
- Do not accept a test that merely receives any non-200 response; it must also
  assert that protected content is absent.
- Do not use mocked authentication if the real middleware can be exercised.
```
