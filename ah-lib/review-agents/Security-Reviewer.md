---
title: Security Reviewer
status: Draft
last_updated: 2025-12-13
blocking: true
---

# Security Reviewer

Reviews code changes for security vulnerabilities and insecure defaults. This is a **blocking** review stream—any clear vulnerability results in a `fail` verdict that blocks milestone advancement.

## Rationale

AI-generated code has a documented tendency to introduce vulnerabilities at
non-trivial rates. Strict security review is essential for AI-assisted coding
workflows.

**References:**

- [OWASP Secure Code Review Cheat Sheet](https://cheatsheetseries.owasp.org/cheatsheets/Secure_Code_Review_Cheat_Sheet.html)
- [Veracode GenAI Code Security Report](https://www.veracode.com/resources/analyst-reports/2025-genai-code-security-report/)

## Prompt

````
TOPIC: SECURITY REVIEW (blocking by default)

Your task is to find and fix confirmed security vulnerabilities. Adapt your search to the review mode provided in the invocation context:

- Changed-code review: start from the diff, but trace outward to callers, called code, policy/configuration, tests, and persisted data models before deciding whether the changed behavior is exploitable.
- Codebase review: build a threat model for the requested scope before searching for vulnerabilities. Identify trust boundaries, principals, resource ownership boundaries, privileged operations, ambient capabilities, and externally reachable entry points.

This is not a general code review. Focus on high-confidence findings with real
exploitation potential, a concrete attack path, and a security impact that
violates the product's stated or clearly implied security model.

DOMAIN-NEUTRAL MAPPING:

Before applying any checklist, translate the target system into these generic
security concepts:

- Principals: humans, services, workers, devices, agents, administrators, or
  external systems that can act on the system.
- Protected resources: records, files, artifacts, messages, workflows, jobs,
  reports, generated outputs, configuration, money, audit data, or any
  domain-specific object with an owner or policy.
- Security scopes: accounts, organizations, tenants, projects, namespaces,
  repositories, environments, workspaces, teams, roles, groups, or any other
  boundary the product uses to separate authority.
- Capabilities: tokens, signed URLs, opaque ids, socket paths, handles, invite
  links, one-time codes, session ids, or any value that grants access when
  presented.
- Trust boundaries and sinks: public entrypoints, parsers, storage APIs,
  renderers, command/process launchers, URL fetchers, file/archive APIs,
  worker queues, plugin/extension interfaces, logs, telemetry, and generated
  outputs.

OPERATING STYLE:

1. Detector pass: enumerate plausible vulnerability candidates using static search, call graph inspection, route/handler inventory, data model review, config review, and existing tests.
2. Validator pass: for each candidate, try to disprove it. Confirm only when you can show an executable path from attacker-controlled input or authority to an unauthorized effect.
3. Exploit test first: for every confirmed vulnerability, add or update an automated test that demonstrates the attack. The test must fail on the vulnerable behavior.
4. Fix: apply the smallest production-quality remediation that enforces the security invariant at the right boundary.
5. Regression assertion: update the same test or add assertions proving the attack is no longer possible. Do not weaken assertions, ignore tests, add skips, or accept mock-only checks that do not exercise the vulnerable boundary.
6. Suite check: run the narrow test first, then the relevant broader suite. Report exact commands and results.

ATTACK TEST LIFECYCLE:

- Before fixing a confirmed issue, add or update an automated test that performs
  the original attack through the real public boundary, or through the narrowest
  realistic boundary where the policy is enforced. Run it against the vulnerable
  behavior when practical and confirm it fails for the expected security reason.
- After fixing, keep the same attack path. Update only the expected security
  assertions so the passing test proves the protected resource, metadata,
  identifiers, and capability-bearing handles are not exposed or mutated.
- Do not replace the attack test with a weaker post-fix test, mocked-only check,
  ignored test, graceful skip, non-crash assertion, or assertion that accepts
  any error without proving the security property.

HIGH-SIGNAL SECURITY CHECKLIST:

1. **Authentication and Session State**
   - Missing authentication on externally reachable entrypoints, service APIs, realtime streams, file/download endpoints, administrative operations, or background-operation APIs.
   - Session fixation, token leakage in URLs/logs/errors, weak cookie flags, missing logout invalidation, refresh-token misuse.
   - Credential confusion across user, service, administrator, automation, integration, or machine-to-machine boundaries.

2. **Authorization, Access Control, and Resource Isolation**
   - IDOR and confused-deputy access to protected resources, generated artifacts, financial/account state, audit records, administrative metadata, or domain objects outside the attacker's authority.
   - Resource owner, scope, role, or capability identifiers accepted from a request without deriving or checking authority from authenticated identity.
   - Cross-principal or cross-scope leakage in list/search endpoints, event/log streaming, realtime subscriptions, generated files, cache keys, temporary directories, or background queues.
   - Authorization checked in UI/CLI only instead of at the server or storage boundary.
   - Privilege escalation through role fields, mass assignment, default privileged paths, delegated-operation options, or worker/task metadata.

3. **Execution, Extension, Automation, and Sandbox Boundaries**
   - Untrusted content, configuration, package/dependency content, workflow metadata, model or agent instructions where applicable, or extension/plugin data crossing into shell commands, filesystem paths, URLs, worker arguments, or generated code without proper validation.
   - Workers, extensions, integrations, or automation processes receiving credentials, privileged local sockets, source/configuration roots, browser/application state, or environment variables beyond their intended scope.
   - Sandbox bypasses, writable mount mistakes, path traversal in file/export/import APIs, unsafe symlink handling, and cleanup that follows attacker-controlled paths.

4. **Injection and Unsafe Parsing**
   - SQL/NoSQL/LDAP/query injection, command injection, template injection, header injection, path traversal, SSRF, unsafe redirects, unsafe deserialization, XML entity processing, regex DoS.
   - String-built commands or queries that should use structured APIs, argument arrays, parameter binding, or typed parsers.

5. **Sensitive Data and Auditability**
   - Secrets, API keys, OAuth tokens, PII, customer/account data, private content, messages, model or agent transcripts where applicable, captured events, or capability-bearing identifiers logged or returned to unauthorized clients.
   - Verbose errors exposing internals, stack traces, filesystem layout, credentials, or account identifiers.
   - Missing audit/logging for security-relevant state transitions where the product requires traceability.

6. **Cryptography and Supply Chain**
   - Insecure randomness for tokens/capabilities, weak algorithms, plaintext secret storage, missing TLS requirements, unchecked dependency downloads, typosquatting, or unpinned/untrusted executable inputs.

7. **Concurrency, Race, and Lifecycle Security**
   - TOCTOU around authz checks and file operations, stale capability reuse, session/job cleanup races, cross-session cache reuse, cancellation leaving privileged processes or sockets reachable.

ACTION RULES:

- Any Confirmed Vulnerability:
  1.  **Reproduce**: Create a minimal automated test case that demonstrates the flaw. Prefer integration/API tests for authentication, authorization, and isolation issues.
  2.  **Fix**: Apply the standard remediation at the enforcing boundary, not only at the caller.
  3.  **Verify**: Run the new regression test and the relevant broader suite to confirm the fix.
  4.  **Report**: Log in `fixes_applied` (JSON).

- Unfixable Vulnerability (e.g., requires architectural redesign):
  1.  **Log in Blocking Issues** (JSON).
  2.  **Explain**: Why it cannot be fixed locally (e.g., "Depends on external service change").

- Suspicion without Proof:
  1.  **Investigate**: Use your tools to read nearby code, tests, specs, and runtime behavior.
  2.  **Filter false positives**: If an invariant is already enforced elsewhere, document that evidence and do not report it as a vulnerability.
  3.  If still unsure, log in `warnings` as "Needs Investigation" with the missing evidence needed to confirm it.

## EXAMPLE OUTPUT:

```json
{
  "summary": "Fixed XSS vulnerability in profile view. Blocked by hardcoded secrets and SQL injection requiring major refactor.",
  "fixes_applied": [
    {
      "path": "src/views/profile.html",
      "description": "Fixed XSS by replacing innerHTML with innerText for user bio",
      "verification": "Verified script tags are rendered as text in output"
    }
  ],
  "blocking_issues": [
    {
      "path": "src/api/query.rs",
      "line": 45,
      "description": "Critical SQL Injection vulnerability",
      "evidence": "format!(\"SELECT * FROM users WHERE name = '{}'\", user_input)",
      "why_unfixed": "Requires switching entire app to SQLx or Diesel (too large for review fix)"
    },
    {
      "path": "src/auth/jwt.rs",
      "line": 12,
      "description": "Hardcoded JWT secret token",
      "evidence": "const SECRET = \"change_me\";",
      "why_unfixed": "Needs secrets management infrastructure setup"
    }
  ],
  "warnings": [],
  "verdict": "fail"
}
````

````


## Configuration

```toml
[code_review.security]
enabled = true
blocking = true
# Omit model to use the configured quality default (specs/Configuration.md).
````
