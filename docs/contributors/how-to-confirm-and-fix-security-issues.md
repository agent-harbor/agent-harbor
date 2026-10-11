# How to Confirm and Fix Security Issues

<!-- cspell:words callees IDOR tmux -->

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

## Run the Review System

Use `ah review` to launch the built-in review agents. Choose the review subject
first:

- `ah review changes [COMMIT|BRANCH|RANGE]`: review a diff, commit, branch, or
  revision range. When the target is omitted, the command reviews staged
  changes, then unstaged changes, then the last commit.
- `ah review codebase`: review the current tracked codebase without assuming a
  diff. Use this for system-wide security review, architecture review, or a
  subsystem review driven by `--path` and `--focus`.

For security campaigns, prefer the focused security suite unless you deliberately
want one broad security reviewer:

```bash
# One broad security reviewer across the tracked codebase.
ah review codebase --security

# Full focused security suite across the tracked codebase.
ah review codebase --security-suite

# Full focused security suite over a changed range.
ah review changes main..HEAD --security-suite
```

The focused security suite currently runs these reviewers:

- `security-access-control`: authorization, object ownership, IDOR, and
  cross-tenant access
- `security-auth`: authentication, sessions, credentials, CSRF, and browser/API
  boundary behavior
- `security-execution-boundaries`: command execution, extension, automation,
  sandbox, and workspace boundaries
- `security-injection`: injection, unsafe parsing, deserialization, path
  traversal, and command construction
- `security-secrets`: secret handling, data exposure, logging, auditability, and
  cache/artifact retention
- `security-lifecycle`: lifecycle races, stale capabilities, cleanup, replay,
  and state transitions

Narrow the campaign when the target is known:

```bash
ah review codebase \
  --security-suite \
  --path platform \
  --focus "Commercial multi-tenant platform: authentication, tenant isolation, hosted REST APIs, browser session boundaries, and tenant-scoped background work"
```

Use `--focus` for free-form instructions about the system, process, threat model,
or attack class. Repeat it when a campaign has multiple independent concerns.
Use `--path` to bind the reviewer to a subsystem; reviewers may inspect direct
callers, callees, tests, generated contracts, and configuration needed to prove
or fix scoped issues, but they should not drift into unrelated code.

Before launching expensive reviewers, inspect the exact prompts and launcher
commands:

```bash
ah review codebase \
  --security-suite \
  --path platform \
  --focus "Tenant isolation and hosted API authorization" \
  --dry-run \
  --print-prompts
```

## Workspace Isolation

For codebase security campaigns, run focused reviewers in isolated workspaces so
they can execute concurrently and make exploratory changes without corrupting
each other:

```bash
ah review codebase \
  --security-suite \
  --working-copy isolated \
  --multiplexer tmux \
  --focus "Commercial multi-tenant platform"
```

Concurrency defaults depend on workspace isolation:

- isolated working copies: all selected reviewers run concurrently by default
- in-place working copy: reviewers run sequentially by default
- `--jobs <N>`: caps or overrides the number of concurrent reviewers

Use `--jobs` when you want fewer active panes or when you intentionally want
multiple in-place reviewers:

```bash
# Cap an isolated security suite to three active reviewers.
ah review codebase --security-suite --working-copy isolated --jobs 3

# Deliberately run two reviewers in the same checkout.
ah review codebase --security-suite --working-copy in-place --jobs 2
```

Use `--fs-snapshots <TYPE>` to select the isolation backend when needed. Use
`--keep-workspaces` only for debugging; otherwise `ah review` automatically
cleans prepared workspaces and multiplexer windows after reports are archived.
For interrupted runs, clean up from the saved run directory:

```bash
ah review cleanup target/ah-review/<RUN_ID>
```

The cleanup manifest is `parallel-reviewers.json` inside the run directory. It
records reviewer workspaces, cleanup tokens, report locations, and status files.

## Monitor Review Sessions

`ah review` runs as a workflow task on the local daemon (starting it when
needed), and every reviewer is a session of that task: the daemon launches it
through the same `ah codex`, `ah claude`, … launcher an operator would type, and
records its events durably. `ah session` commands use an explicitly configured
remote REST target when present. Without one, they discover or auto-start the
local daemon before inspecting sessions.

Use the CLI to verify that review sessions are visible outside the multiplexer:

```bash
ah session list --status running
ah session show <SESSION_ID>
ah session logs <SESSION_ID> --tail 200
ah session timeline <SESSION_ID>
```

When using `--multiplexer tmux`, also inspect panes directly if a reviewer looks
stalled:

```bash
tmux list-windows
tmux list-panes -a
tmux capture-pane -p -t <TARGET>
```

If the multiplexer shows active reviewers but `ah session list --status running`
does not, treat that as a product bug. The daemon/session APIs are part of the
review system contract because they are how the tray icon, WebUI, and CLI
observe running work.

## Use Review Reports

Each run writes prompts and JSON reports under the review run directory, by
default `target/ah-review/<RUN_ID>/`:

- `prompts/*.prompt.md`: generated prompts for each reviewer
- `reports/ah-review-*.json`: archived reviewer reports for isolated runs
- `ah-review-*.json`: reviewer reports for in-place runs
- `ah-review-*.status`: reviewer process exit status files
- `parallel-reviewers.json`: isolated workspace cleanup manifest

Security reviewer reports are triage input. A report is not enough to accept a
security fix. For each claimed vulnerability:

1. Check that the reviewer identified a concrete attacker, violated policy, and
   attack path.
2. Check that the report cites an automated test or PoC. Manual inspection alone
   is not confirmation.
3. Reproduce or preserve the attack test in the main fix workspace.
4. Fix the implementation at the enforcement boundary.
5. Keep the same attack path and turn the test into the passing regression.
6. Run focused tests, `just test-rust`, `just lint-rust`, and `prek run`.
7. Have an independent verifier reject weak tests, skipped tests, softened
   assertions, mocked-away boundaries, missing status updates, and full-suite
   regressions.

Do not commit reviewer output as a security fix unless the fix has gone through
the attack-test-first loop below.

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

## Review System References

The reusable review prompts live in `ah-lib/review-agents/`. The CLI contract is
documented in `specs/CLI.md`. Research that informed the reviewer design
belongs in `docs/research/Agentic-Security-Review-Prompting.md`, not in this
operator guide.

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
such as a git worktree, AgentHarborFS branch, filesystem snapshot, or equivalent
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
- Recheck AgentHarborFS branch ownership before reading session file content.

Verification:
- just test-rust-single test_agentharborfs_rest_resources_are_isolated_by_authenticated_tenant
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
