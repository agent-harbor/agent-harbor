# How to Confirm and Fix Security Issues

<!-- cspell:words Naptime interprocedural callees Strix iCodeReviewer taskflow CodeQL seclab -->

This guide describes the required workflow for handling suspected security
issues in Agent Harbor. The goal is to avoid paper fixes: every issue must be
confirmed by an automated attack test, fixed, and then re-verified by focused
and full-suite checks.

Use this workflow for authentication, authorization, tenant isolation, secret
handling, sandboxing, filesystem access, request routing, hosted platform
behavior, or any change that could expose data or capabilities across trust
boundaries.

## Default Security Campaign

The default workflow is a security campaign, not a single review comment or a
single patch. Each campaign should preserve evidence from discovery through
verification so a later reviewer can tell exactly why the issue was real and why
the fix is complete.

Run the campaign in this order:

1. **Prepare the baseline**: start from the intended base branch, make sure the
   working tree is understood, and identify the spec, implementation, and
   deployment mode being reviewed.
2. **Map the promise**: state the security invariant before reporting findings.
   For multi-tenant systems, name the tenant, account, principal, credential,
   resource owner, and operation.
3. **Use focused reviewers**: run specialized review passes for the relevant
   risk classes, such as authentication, authorization, tenant isolation,
   sandbox/filesystem boundaries, secret handling, and session lifecycle. Their
   output is candidate evidence, not a completed fix.
4. **Confirm every candidate with an attack test**: before changing production
   code, add an automated test or PoC that attempts the forbidden action through
   the real boundary and demonstrates the vulnerable behavior when practical.
5. **Fix the enforcement boundary**: patch the last shared boundary before a
   protected resource is read, written, diffed, streamed, materialized, or
   returned.
6. **Transform the same test into the regression**: keep the original attack
   path and update only the expected assertions so the passing test proves the
   attack is blocked and no protected data or capability leaks.
7. **Run focused and full verification**: run the new test, nearby tests, the
   full required suite, lint, and pre-commit checks. Investigate every failure
   encountered during validation, even when it appears pre-existing.
8. **Send the result to an independent verifier**: the verifier checks the spec,
   implementation, test strength, status updates, and full-suite results. The
   verifier rejects weak assertions, ignored tests, environment-only skips,
   mocked boundaries, and fixes that only hide the issue at a caller or UI
   layer.
9. **Sweep adjacent paths**: search for equivalent bypasses in neighboring
   endpoints, related ids, background jobs, stream/diff/materialization paths,
   and fallback routes. Repeat the attack-test-first loop for each confirmed
   issue.
10. **Commit only verified work**: commit after the verifier confirms that the
    tests are strong, the full suite passes, and any status or handoff files
    accurately describe the final state.

This sequence is mandatory for confirmed security issues. A finding is not
confirmed until there is a concrete attack path and automated evidence. A fix is
not complete until that evidence has been turned into a passing regression and
reviewed independently.

## Core Rule

Do not fix a suspected vulnerability only by inspection.

First write a test that demonstrates the attack or policy bypass. Run it against
the vulnerable code when practical and confirm that it fails for the right
reason. Then fix the implementation and update only the expected assertions so
the same test proves the attack no longer works.

Never make the test pass by weakening assertions, ignoring tests, narrowing the
scenario until it no longer exercises the vulnerable path, adding graceful skips,
or checking only for a non-crash result.

## Attack Test Lifecycle

Every confirmed vulnerability should move through one test lifecycle:

1. **Attack reproduction**: add an automated test that performs the forbidden
   action through the real boundary and fails against the vulnerable behavior.
2. **Implementation fix**: change production code at the enforcement boundary,
   not only in the caller, UI, or test fixture.
3. **Regression verification**: keep the attack scenario and turn its expected
   assertions into the security invariant. The passing test must prove the
   protected resource, metadata, identifiers, and capability-bearing handles are
   not exposed or mutated.

Do not replace the attack test with a weaker post-fix test. The most valuable
evidence is the continuity between the failing exploit reproduction and the
passing regression assertion.

## Workflow

1. Read the relevant spec and implementation.

   Identify the security promise in the spec, not just the behavior currently
   implemented. For multi-tenant code, explicitly identify the tenant boundary,
   the credential type, the resource owner, and the operation being attempted.

2. State the threat model.

   Write down who the attacker is, what credential they have, what resource they
   are trying to access or mutate, and what response would constitute a leak.
   This keeps the test anchored in an actual vulnerability.

3. Add a negative regression test.

   The test must perform the attack using the public API or the narrowest
   realistic internal boundary. It must assert both of these:
   - the protected operation is denied or filtered
   - the response does not reveal sensitive identifiers, content, metadata, or
     capability-bearing handles

   For tenant isolation, test with two real tenants and real tenant-bound
   credentials. Include poisoned metadata cases when an attacker could influence
   references such as session ids, branch ids, snapshot ids, task ids, workspace
   paths, or ownership fields.

4. Confirm the test exposes the issue.

   Run the focused test before or during the fix when practical. Capture the
   failure mode in your notes or commit message. The failure should demonstrate
   the policy break, not an unrelated setup error.

5. Fix the implementation at the enforcement boundary.

   Prefer central authorization helpers and tenant-scoped store APIs. If a
   handler accepts an identifier, recheck ownership immediately before reading,
   mutating, materializing, diffing, streaming, or returning that resource. Do
   not rely only on earlier list filters if later code dereferences ids again.

6. Re-run focused tests.

   Run the new regression and nearby tests that cover the same boundary. If the
   fix touches shared infrastructure, also run related scenario or E2E tests.

7. Run required project checks.

   At minimum, run:

   ```bash
   just test-rust
   just lint-rust
   prek run
   ```

   Do not disable tests, weaken assertions, or introduce skips to make these
   pass. Any failure encountered while validating the security change must be
   investigated and fixed, even if it appears pre-existing.

8. Review again after the fix.

   Re-read the changed code and adjacent paths with the original threat model in
   mind. Security fixes often expose similar bypasses in neighboring endpoints.
   Add follow-up tests and fixes before declaring the work complete.

## Evidence Ledger

Keep a short evidence ledger in the issue, status file, commit body, or handoff
notes for each vulnerability:

- spec promise or policy invariant
- attacker identity, credentials, and tenant or principal context
- protected resource and forbidden operation
- vulnerable path or missing enforcement boundary
- attack test name and the failure it demonstrated
- production fix and why it is at the correct boundary
- regression assertions that prove the attack no longer works
- focused tests, full-suite command, lint, and pre-commit results
- adjacent paths reviewed and any follow-up issues opened

The ledger is part of the security artifact. It prevents a speculative finding
from being treated as confirmed and prevents a patch from being accepted without
proof that it blocks the original attack.

## Current Agent Security Review Signals

Recent public research and product documentation are converging on a few useful
patterns for agent-driven security review:

- Agent reviews need repository context and tool use. Google Project Zero's
  Project Naptime argues that vulnerability research agents should mimic a human
  security researcher workflow, use code browsing, Python, debugging, and
  reporting tools, and verify findings automatically:
  <https://projectzero.google/2024/06/project-naptime.html>.
- Security findings should be validated before they are trusted. OpenAI Codex
  Security builds a codebase-specific threat model, explores realistic attack
  paths, attempts to reproduce each issue in an isolated environment, proposes a
  minimal patch, and revalidates after remediation:
  <https://help.openai.com/en/articles/20001107-codex-security>.
- Commit and diff review should be threat-model aware. OpenAI's Aardvark
  description uses a pipeline of repository analysis, commit scanning against a
  threat model, sandbox validation, patching, and human review:
  <https://openai.com/index/introducing-aardvark/>.
- Interprocedural context matters. The JitVul benchmark found that ReAct-style
  agents that iteratively retrieve callers and callees are better at
  distinguishing vulnerable and patched code than isolated function prompts,
  while pairwise evaluation catches misleading vulnerability labels:
  <https://arxiv.org/abs/2503.03586>.
- Secure code generation remains difficult even for agents. SecRepoBench found
  that code agents outperform standalone LLMs on secure code completion, but
  secure completion in real repositories remains hard:
  <https://arxiv.org/abs/2504.21205>.
- Pre-commit agentic secure code review benefits from security-specific memory
  and tool-backed navigation. AgenticSCR reports substantially better secure
  code review comments than a static LLM baseline:
  <https://arxiv.org/abs/2601.19138>.
- Product systems expose prompt surfaces as repository guidance. GitHub Copilot
  supports repository-wide and path-specific code review instructions, with a
  documented 4,000-character limit per instruction file for code review:
  <https://docs.github.com/en/copilot/how-tos/use-copilot-agents/request-a-code-review/use-code-review>.
  CodeRabbit similarly treats path instructions as targeted supplements for
  known review gaps:
  <https://docs.coderabbit.ai/configuration/path-instructions>.
- Mature agent products separate finding, validation, and remediation. Claude
  Code Review uses multiple specialized agents, verifies candidate findings,
  deduplicates them, and ranks them by severity:
  <https://code.claude.com/docs/en/code-review>. Its security guidance plugin
  runs independent model-backed reviews at edit, turn, commit, and push time and
  supports project security guidance files:
  <https://code.claude.com/docs/en/security-guidance>.
- Dynamic adversarial products emphasize proof-of-concept validation. Strix
  describes teams of agents that run applications dynamically and validate
  findings through real PoCs:
  <https://github.com/usestrix/strix>.
- The agent workflow itself is part of the attack surface. OWASP's Agentic
  Skills guidance recommends sandboxing, network restrictions, permission
  review, version pinning, and audit logging for reusable agent skills:
  <https://owasp.org/www-project-agentic-skills-top-10/>.

The practical conclusion for this repository is: prompts should not merely ask
an agent to "look for security issues." They should force the agent to state the
threat model, inspect the relevant call graph and trust boundaries, demonstrate
the attack with an automated test or PoC, patch the enforcement boundary, and
hand the result to an independent verifier.

## Published Prompt Inventory

Most commercial agent-security products document behavior and configuration
surfaces, but not their internal prompts. The reusable prompt text that is
currently most useful for Agent Harbor comes from open repositories and
research artifacts:

- Anthropic's Claude Code Security Review repository publishes both a Python
  prompt template and a Claude Code slash command for PR/branch security review:
  <https://github.com/anthropics/claude-code-security-review/blob/main/claudecode/prompts.py>
  and
  <https://github.com/anthropics/claude-code-security-review/blob/main/.claude/commands/security-review.md>.
  The important reusable structure is: inject git status, modified files,
  commit log, and full diff; limit the scope to newly introduced security
  impact; enumerate vulnerability classes; require file, line, severity,
  exploit scenario, recommendation, and confidence; then run a separate
  false-positive filtering pass with hard exclusions and a minimum confidence
  threshold.
- AgenticSCR publishes detector and validator sub-agent prompt skeletons in the
  paper text:
  <https://arxiv.org/abs/2601.19138>. The useful pattern is a sequential
  detector-validator chain. The detector loads SAST-rule memory, finds diff
  changes, examines them through SAST patterns, and emits localized review
  comments. The validator loads CWE knowledge, reads the detector's JSON, and
  filters comments that do not map to real weaknesses.
- The JitVul / AgentVul artifact includes literal vulnerability-classifier
  prompts and a ReAct scaffold:
  <https://arxiv.org/abs/2503.03586>. The classifier prompts use explicit
  vulnerable/not-vulnerable labels and optional CWE output; the agent prompt
  uses a tool loop for retrieving callers, callees, and function bodies. This
  is most useful for benchmark-style classifiers and call-graph exploration,
  not as a complete fix workflow.
- GitHub Security Lab's `seclab-taskflow-agent` publishes reusable taskflow and
  personality prompts:
  <https://github.com/GitHubSecurityLab/seclab-taskflow-agent>. The CVE example
  is highly vulnerability-pattern-specific, uses a CodeQL database, forbids
  speculation, requires code examples for claims, and stores concise audit notes
  in memory:
  <https://github.com/GitHubSecurityLab/seclab-taskflow-agent/blob/main/examples/taskflows/CVE-2023-2283.yaml>.
- Strix publishes a large system prompt and security skills:
  <https://github.com/usestrix/strix>. Its useful prompt patterns are
  scope-verified authorization, mandatory static and dynamic validation for
  white-box work, source-aware SAST triage, nested discovery-validation-reporting
  agent chains, and PoC-backed reporting before remediation.
- iCodeReviewer does not publish the full prompt bank, but its paper documents
  a prompt-expert architecture:
  <https://arxiv.org/abs/2510.12186>. The useful pattern is to route only
  relevant specialist prompts based on lightweight static features, then use
  analysis prompts for value, type, checks, taint, data/control flow, and call
  relationships before a determination prompt evaluates the security issue.

Do not copy these prompts wholesale into Agent Harbor. Instead, translate their
tested structures into version-controlled review-agent prompts that fit the
Shared Review Harness and the cache-friendly prompt layout in
`specs/Public/Long-Horizon-Task-Execution.md`: static reusable role and method
first, learned context second, milestone-specific diff/spec/task last.

## Test Standards

Security regression tests must be strong enough to fail on the vulnerable
behavior and pass only when the security property is restored.

Good tests:

- use real authentication or session mechanisms for the mode under test
- verify unauthorized API access returns the correct denial semantics
- verify browser routes do not return protected HTML shells or app payloads
- assert sensitive body content is absent, not just that the status is non-200
- cover same-tenant success where useful, so the fix does not break legitimate
  access
- create unique log files when adding Rust tests, following the project test
  logging guidelines

Weak tests to reject:

- tests that only check for no panic
- tests that accept any error without checking for data leakage
- tests that use mocked authorization when the real middleware is available
- tests that bypass the public handler being fixed
- tests hidden behind `ignore`, feature gates, environment-only skips, or
  weakened assumptions

## Reusable Prompt Patterns

Use these prompt patterns when assigning work to an agent. Prefer one focused
prompt per pass instead of one large prompt that mixes discovery, fixing, and
review.

### Threat Model Discovery

```text
Review the spec and implementation for this feature before making edits.

Produce a concise threat model with:
- attacker identity and credentials
- trusted and untrusted inputs
- principal, account/tenant if present, session, job, filesystem, and network
  trust boundaries
- sensitive resources and capability-bearing identifiers
- entry points that can cross those boundaries
- assumptions that need confirmation in tests

Inspect the call graph from public handler to authorization check to storage or
side-effect boundary. Do not report a vulnerability unless you can identify the
exact policy promise that would be violated.
```

### Vulnerability Confirmation

```text
For each suspected issue, first add an automated negative test that demonstrates
the attack. The test must use the public API or the narrowest realistic boundary
and must assert that sensitive content, identifiers, metadata, and capability
handles are not exposed.

Run the focused test before fixing when practical and confirm that it fails for
the vulnerable behavior, not because of unrelated setup. Do not weaken
assertions, ignore tests, add environment skips, or replace the attack with a
mock that bypasses the affected authorization path.

After fixing, keep the same attack path and update only the expected security
assertions. The final passing test must still attempt the original attack and
must prove the protected data or capability is absent.
```

### Detector-Validator Review Chain

```text
Detector pass:
Review the current milestone diff against the relevant spec and security rules.
Map changed entry points, trust boundaries, tenant/resource ownership checks,
and sensitive sinks. Emit candidate vulnerabilities only when there is a
realistic attacker, affected resource, and violated policy promise. For each
candidate, include file, line, category, CWE or project policy class when known,
attack sketch, required evidence, and confidence. Do not fix code in this pass.

Validator pass:
Read the detector's candidates and independently validate each one. Reject
candidates that are best-practice advice, speculative, duplicate, test-only,
client-only authorization concerns, or lacking a concrete attack path. For each
confirmed issue, write or specify the negative regression test that must fail on
the vulnerable code and pass only after the fix. Escalate only confirmed issues
to the implementation-fix pass.
```

### Implementation Fix

```text
Fix only confirmed vulnerabilities. Apply the fix at the enforcement boundary:
the last point before reading, writing, diffing, streaming, materializing, or
returning a protected resource.

Prefer shared authorization helpers and tenant-scoped store APIs. If metadata
contains related ids, recheck ownership of each related resource before use.
Keep the patch minimal and preserve same-tenant success behavior.
```

### Independent Security Review

```text
Review this change as an independent security reviewer. Assume the implementing
agent may have missed an adjacent bypass.

Verify:
- every claimed vulnerability has a strong regression test
- no test is ignored, skipped, narrowed, or weakened
- the tests fail on the vulnerable behavior or clearly would have failed
- the fix is at the enforcement boundary, not only at a list or UI layer
- same-tenant legitimate behavior still works
- focused tests and the required full suite pass
- status or handoff updates accurately describe the code and test state

If any check fails, do not accept the milestone. Report the concrete issue and
the exact follow-up fix required.
```

### Adjacent-Path Sweep

```text
Using the original threat model, search adjacent handlers and storage APIs for
the same pattern. Focus on direct id lookups, related ids from metadata, stream
and diff endpoints, SPA fallback/static routes, background task fan-out, and
admin-only paths.

For each equivalent bypass, write a failing attack test first, then fix and
verify it. Do not report speculative issues without a realistic attack path.
```

### Agent Workflow Hardening

```text
Before running agents on security work, confirm their operating constraints:
- one editing agent at a time
- no automatic merge or deploy
- limited network access unless needed for the task
- no secrets in prompts, test fixtures, instruction files, or logs
- reusable prompts and skills are version-controlled and reviewed
- tool calls, test commands, and validation results are captured in final notes

Treat checked-in agent instructions, skills, hooks, and MCP/tool configuration
as executable security-sensitive code.
```

## Multi-Tenant Isolation Checklist

For every multi-tenant security review, check both the spec and the code for
these properties:

- unauthenticated requests cannot access tenant-scoped API routes
- JWTs require tenant scope in multi-tenant mode
- issuer, audience, expiry, and algorithm validation are configured for hosted
  production
- browser sessions map to exactly one tenant and state-changing requests require
  CSRF protection
- admin routes are denied to non-admin users, including static asset and SPA
  fallback paths
- list endpoints are tenant-filtered
- direct `GET`, `PUT`, `POST`, `DELETE`, stream, diff, manifest, blob, file, and
  materialization endpoints recheck ownership by id
- background fan-out and lifecycle operations use tenant-scoped task/session
  lookups
- share tokens are explicit capabilities and cannot be created, revoked, or
  guessed by another tenant
- test-only routes such as mock control endpoints are not available in
  production deployments

Pay particular attention to endpoints that first prove ownership of one object
and then dereference related ids from metadata. Those related ids need their own
authorization checks before use.

## Review and Sub-Agent Protocol

When using sub-agents or reviewers, keep edit ownership explicit. Discovery
reviewers can run concurrently only when each reviewer has an isolated workspace
such as a git worktree, AgentFS branch, filesystem snapshot, or equivalent
backend. Without workspace isolation, run reviewers sequentially by default.

Only one agent should modify a given working tree at a time. If multiple
reviewers run in isolated workspaces, treat their findings as candidate evidence
and perform implementation in a controlled fix workspace after triage.

Recommended roles:

- coordinator: owns the campaign plan, assigns focused review passes, keeps the
  evidence ledger current, re-reads the spec and implementation after each fix,
  and decides when adjacent-path review is needed
- discovery reviewer: inspects the spec and implementation for a specific risk
  class and reports only candidates with a realistic attacker, policy promise,
  and attack path
- implementation agent: writes the vulnerability test, confirms the vulnerable
  behavior when practical, applies the fix, and updates status documents when
  relevant
- verification reviewer: verifies the test is not weak, skipped, overly mocked,
  or narrowed; runs focused and full-suite checks; confirms status updates are
  true

Reviewers should record how they monitored long-running sessions and where the
logs or session events can be inspected. When using Agent Harbor review
sessions, periodically check the running sessions through the CLI and daemon API
so the campaign can be audited from outside the terminal multiplexer.

Verification reviewers may commit once a fix is confirmed and there are no
regressions. Implementation agents should not commit until review is complete,
unless the task explicitly says otherwise. If a reviewer finds a regression or a
weak test, send the work back through the attack-test-first loop instead of
committing a partial fix.

## Commit Expectations

Security commits should say what attack was blocked and which tests prove it.
Use the project commit-message rules and include a verification section.

Example body:

```text
Summary:
- Add a regression test for a cross-tenant branch metadata poisoning attack.
- Recheck AgentFS branch ownership before reading session file content.

Verification:
- just test-rust-single test_agentfs_rest_resources_are_isolated_by_authenticated_tenant
- just test-rust
- just lint-rust
- prek run
```

## Completion Criteria

A security issue is complete only when:

- the spec-level security promise is understood
- an automated negative test demonstrates the attack
- the implementation blocks the attack at the correct boundary
- focused tests pass
- the full required suite passes
- lint and pre-commit checks pass
- a follow-up review finds no equivalent bypass in adjacent paths
- the final notes identify any remaining operational caveats
