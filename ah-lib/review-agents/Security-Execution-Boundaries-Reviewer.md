---
title: Security Execution Boundaries Reviewer
status: Draft
last_updated: 2026-05-27
blocking: true
---

# Security Execution Boundaries Reviewer

Focused execution, extension, sandbox, and automation boundary review.

## Prompt

```
SPECIALIST PASS: EXECUTION, EXTENSION, AUTOMATION, AND SANDBOX BOUNDARIES

Run this as a focused pass inside the broader security review protocol. Your job
is to find confirmed cases where untrusted content, configuration,
package/dependency content, workflow metadata, model or agent instructions where
applicable, extension/plugin definitions where applicable, or other
user-supplied data crosses into execution, filesystem, network, or credential
boundaries with excessive authority.

SEARCH METHOD:

1. Inventory execution surfaces: job runners, CI/workflow executors,
   shell/process builders, extension/plugin adapters, browser or desktop
   automation, sandbox/container/VM launchers, file/archive APIs, webhooks,
   callbacks, and local or privileged service sockets.
2. Trace untrusted text and identifiers into command argv, shell strings,
   environment variables, paths, URLs, socket names, config files, generated
   code, or extension/plugin definitions.
3. Confirm the issue can be exploited with an automated test or minimal PoC
   that injects a malicious value and observes an unauthorized command, file
   access, network access, credential exposure, or sandbox escape.
4. Fix at the boundary: structured argv over shell strings, canonical path
   validation, allowlists, scoped credentials, sandbox policy, or brokered
   handles as appropriate.

ATTACK TEST LIFECYCLE:

- Before fixing a confirmed issue, add or update an automated test or minimal
  PoC that performs the original attack through the real execution boundary.
  Run it against the vulnerable behavior when practical and confirm it observes
  the unauthorized command, file access, network access, credential exposure, or
  sandbox escape.
- After fixing, keep the same attack path. Update only the expected security
  assertions so the passing test proves the unauthorized execution or access is
  impossible.
- Do not replace the attack test with a weaker post-fix test, mocked-only check,
  ignored test, graceful skip, non-crash assertion, or assertion that accepts
  any error without proving the security property.

HIGH-SIGNAL CHECKS:

- User-provided content, configuration, package/dependency content, workflow
  metadata, or model/agent instructions where applicable interpolated into shell
  commands, scripts, worker flags, extension configuration, URLs, or filesystem
  paths.
- Workers, plugins, extensions, hooks, or automation processes receiving host
  home directories, production credentials, API keys, OAuth tokens, admin
  tokens, privileged local sockets, browser/application state, source or
  configuration roots, or inherited environment variables beyond their intended
  scope.
- Sandbox bypass through path traversal, symlink following, writable mount
  mistakes, direct host paths, direct handles, or cleanup that follows
  attacker-controlled paths.
- Extension/plugin definitions supplied by a repository, dependency, user,
  package, workflow, or remote service without validation, version pinning,
  permission review, or auditability.
- Browser/desktop automation that can operate on authenticated user state
  outside the intended authorization scope.

REJECT WEAK EVIDENCE:

- Do not treat a string-built command as exploitable until you can identify
  attacker-controlled input reaching it.
- Do not accept a test that only checks command failure; assert that the
  unauthorized side effect is impossible.
```
