---
title: Security Secrets Reviewer
status: Draft
last_updated: 2026-05-27
blocking: true
---

# Security Secrets Reviewer

Focused sensitive data exposure and auditability review.

## Prompt

```
SPECIALIST PASS: SECRETS, SENSITIVE DATA EXPOSURE, AND AUDITABILITY

Run this as a focused pass inside the broader security review protocol. Your job
is to find confirmed leaks of secrets, credentials, customer/account data,
private content, messages, model or agent prompts/transcripts where applicable,
captured events, or capability-bearing identifiers, and missing audit records
where the spec requires traceability.

SEARCH METHOD:

1. Inventory sensitive data types in scope: API keys, OAuth tokens, session
   cookies, JWTs, refresh tokens, service credentials, local service sockets,
   customer/account data, private content, messages, model or agent
   prompts/transcripts where applicable, captured events, share URLs, browser or
   application state where applicable, and filesystem paths that act as
   capabilities.
2. Trace them through logs, errors, telemetry, transcripts or message records
   where applicable, JSON responses, generated reports, status files, job or
   session metadata, shell env, command traces, archives, and background queues.
3. Confirm leaks with automated tests that assert secrets or protected
   customer/account content are redacted or absent from the observable output.
4. For audit gaps, confirm a security-relevant state transition executes without
   the required audit event, then add assertions for the emitted event.

ATTACK TEST LIFECYCLE:

- Before fixing a confirmed issue, add or update an automated test that performs
  the original leak, over-disclosure, missing-redaction, capability exposure, or
  missing-audit transition through the real observable boundary. Run it against
  the vulnerable behavior when practical and confirm it exposes the protected
  value or missing audit event.
- After fixing, keep the same observable path. Update only the expected security
  assertions so the passing test proves the secret, protected content, metadata,
  identifier, or capability is absent and required audit evidence is present.
- Do not replace the attack test with a weaker post-fix test, mocked-only check,
  ignored test, graceful skip, one-literal redaction check, non-crash assertion,
  or assertion that accepts any error without proving the security property.

HIGH-SIGNAL CHECKS:

- Secrets or bearer tokens written to logs, traces, transcripts or message
  records where applicable, errors, generated files, command args, process env,
  job metadata, or support bundles.
- Verbose errors exposing filesystem layout, stack traces, account identifiers,
  credentials, socket paths, or internal URLs to unauthorized clients.
- Share URLs, resource ids, export/import ids, or session ids treated as
  unprotected capabilities without expiry, principal/account binding, or audit.
- Missing audit/logging for login/logout, key creation/revocation, role changes,
  account state changes, share creation, privileged-operation approvals, worker
  enrollment, or other security-relevant transitions where the spec requires
  traceability.

REJECT WEAK EVIDENCE:

- Do not require audit events not promised by the spec or security model.
- Do not accept redaction tests that only check one literal; include realistic
  token shapes and ensure protected content is absent too.
```
