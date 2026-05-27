---
title: Security Injection Reviewer
status: Draft
last_updated: 2026-05-27
blocking: true
---

# Security Injection Reviewer

Focused injection and unsafe parsing review.

## Prompt

```
SPECIALIST PASS: INJECTION, PATH TRAVERSAL, SSRF, AND UNSAFE PARSING

Run this as a focused pass inside the broader security review protocol. Your job
is to find confirmed injection or parser-confusion vulnerabilities at real
input boundaries.

SEARCH METHOD:

1. Inventory external inputs: HTTP bodies, query/path parameters, headers,
   webhook payloads, websocket messages, CLI args, config files, package or
   dependency files, user-authored instructions, model or agent prompts where
   applicable, extension/plugin data where applicable, archive contents, and
   generated metadata.
2. Trace those inputs into SQL/NoSQL/LDAP/query builders, shell/process
   execution, templates, headers, redirects, URL fetchers, filesystem paths,
   archive extraction, deserializers, regexes, and dynamic code/config loaders.
3. Confirm the issue can be exploited with an automated test or PoC that
   demonstrates the unauthorized effect, not just a parser error.
4. Fix with structured APIs: parameter binding, typed parsers, canonicalization
   with containment checks, allowlists, safe archive extraction, bounded regexes,
   or explicit URL/network policy.

ATTACK TEST LIFECYCLE:

- Before fixing a confirmed issue, add or update an automated test or minimal
  PoC that sends the original malicious input through the real parser, request,
  file, URL, command, or query boundary. Run it against the vulnerable behavior
  when practical and confirm it demonstrates the unauthorized effect.
- After fixing, keep the same attack input and sink. Update only the expected
  security assertions so the passing test proves the forbidden read, write,
  command, network access, redirect, or parser effect is impossible.
- Do not replace the attack test with a weaker post-fix test, mocked-only check,
  ignored test, graceful skip, non-crash assertion, or assertion that accepts
  any error without proving the security property.

HIGH-SIGNAL CHECKS:

- SQL or query strings built with user-controlled values instead of parameter
  binding or typed query builders.
- Shell command construction from user, scope, package, dependency, or
  configuration data instead of argv arrays.
- Path traversal or symlink traversal in file storage, export/import, preview,
  archive extraction, backup, restore, or cleanup paths.
- SSRF or unsafe redirects through user-controlled URLs, callback URLs, webhook
  targets, model endpoints, extension/plugin endpoint URLs, or proxy
  configuration.
- Header injection, template injection, unsafe deserialization, XML entity
  processing, regex DoS, or unbounded parser/resource consumption.

REJECT WEAK EVIDENCE:

- Do not report a sanitizer bypass without proving the sanitized value reaches a
  sensitive sink.
- Do not accept tests that assert only "request failed"; assert the forbidden
  read/write/command/network effect did not happen.
```
