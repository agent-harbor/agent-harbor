# Spec-vs-implementation audit: `specs/M*.md` (area ah-top-6a), 2026-12-10

Session `xps-nixos:audit-ah-top-6a@audit-mgr`. These are the top-level `specs/M*.md` files
of agent-harbor, audited against the code and tests at `origin/agents` @
`180492580f716245a328e52dc36e073875986312` (`18049258`). The other half of this area,
`specs/[N-O]*.md`, is ah-top-6b.

Method: read-only (`rg`, path-scoped `git log`, `git blame -L`). No builds or test
runs. Requirements marked Proposed/☐/Planned count as PLANNED and are not filed when
they are missing. Each finding was de-duplicated against `issues/`, milestone KNOWN GAPs
and audit-mgr's `audit-claim` ledger before it was filed.

Classes: OK (as specified) · DIFFERS · MISSING · UNSPECIFIED · CONTRADICTS.

## Sections

| Spec | Lines | Status | D | M | U | C | Issues |
|---|---|---|---|---|---|---|---|
| Model-Selection.md | 86 | done | 1 | 0 | 0 | 0 | 1 |
| Multi-OS-Testing.md (+ Multi-OS-Domain.schema.json) | 406 | done (connectivity stages partly) | 2 | 1 (existing) | 1 | 1 | 3 |
| Mock-Server-Design.md | 573 | done | 1 | 1 | 1 | 0 | 2 |
| Multi-Participant-Sessions.md | 520 | done | 3 | 0 | 0 | 0 | 3 |
| Modular-Nix-Configuration-Guidelines.md | 501 | done (style guide; tree conforms) | 0 | 0 | 0 | 0 | 0 |
| Milestones-Files.md (= ah-lib/specs/Milestones-Files.md, a symlink) | 1473 | done | 8 | 2 | 7 | 4 | 14 |
| Manager-Agent.md part 1 (lines 1–1402, FM-AREQ*) | 1402 | done | 5 | 1 | 5 | 1 | 7 |
| Managed-Agent-Sandbox-Executor.md | 891 | done (almost all ☐ planned) | 0 | 1 | 0 | 0 | 1 |
| Manager-Agent-Invocations.md | 492 | done | 1 | 0 | 0 | 1 | 2 |

## Findings

### Model-Selection.md

- OK: no `--model` without a request (`ah-cli/src/agent/start.rs`, the `explicit_model`
  filter and `remote_proxy_model` exception); the remote-proxy OpenCode exception
  (`ah-agents/src/native_model_policy.rs::opencode_model_for_provider`); passthrough
  after `--` suppresses AH's model (`passthrough_selects_model`); the Codex adapter adds
  `--model` only when one is requested; `AH_MODEL_DEFAULT_<PROVIDER>` overrides
  (`ah-domain-types/src/model_defaults.rs`).
- DIFFERS (low): an agent-specific option set to `default` or empty shadows the general
  `--model` request instead of meaning "no request" →
  `issues/2026-12-10-an-agent-specific-model-option-set-to-default-discards-the-general-model-request.org`.
- Already claimed by 3p-a: `ah amp --model X` is ignored silently instead of failing
  visibly (Model-Selection.md:47).

### Multi-OS-Testing.md

- OK: `ah agent followers run|sync-fence|list|slurp` exist (`ah-cli/src/agent/followers.rs`),
  as do `--host/--tag/--all`, repeatable `--command` and a trailing command; the aggregate
  exit is non-zero on any failure (`RunEverywhereOutcome::aggregate_exit_code`); the
  fleet-availability endpoints exist (`ah-rest-server/src/handlers/executors.rs`); path
  events degrade and re-route (`ah-connectivity/src/lib.rs`); `requiredHosts`,
  `optionalHosts`, `shape` and `leader` are present (`ah-rest-api-contract/src/fleet.rs`).
- DIFFERS (medium): the fleet 409 has no `requirements` object, and its type URI and title
  are wrong →
  `issues/2026-12-10-the-fleet-requirements-unmet-409-carries-no-requirements-object-so-a-client-cannot-read-which-os-or-host-is-short.org`.
- DIFFERS (medium): `slurp` takes one positional fileset, not `--fileset-data/--fileset/--fileset-file`;
  the field is `destination`, not `dest`; `--path` is UNSPECIFIED →
  `issues/2026-12-10-ah-agent-followers-slurp-takes-one-named-fileset-not-the-specified-fileset-data-fileset-and-fileset-file-list.org`.
- CONTRADICTS (low): `fleet.mode` is `multi-os` here, but API.md and the code say `multiOs` →
  `issues/2026-12-10-multi-os-testing-spells-the-fleet-mode-multi-os-but-the-api-and-server-accept-only-multios.org`.
- MISSING, already recorded: a host lost mid-run gets no `unknown` outcome →
  `issues/2026-11-30-run-everywhere-reports-a-host-lost-mid-command-as-an-ordinary-failure-with-no-unknown-outcome.org`.
- Not filed: most problem `type` URIs in `ah-rest-server/src/error.rs` use `docs.example.com`,
  and so does REST-Service/API.md in places. That spans the whole REST spec (another area).

### Mock-Server-Design.md

- OK: the `/__mock__/expect|state|reset|requests` routes, tenant+project isolation, request
  capture with `url_pattern`/`method` filters (`ah-rest-server/src/mock_control.rs`), and
  the TS helper `MockServerClient`/`TestContext` (`webui/e2e-tests/test-helpers/mock-server.ts`).
- DIFFERS (medium): the wire contract is `org_id` with a flat expectation, against the spec's
  `tenant_id` and nested `matcher`; the phase checklist is stale →
  `issues/2026-12-10-mock-server-design-documents-a-mock-control-wire-contract-the-mock-server-does-not-accept.org`.
- MISSING (low): header, body and priority matchers; regex and template URLs; lifecycles;
  delay; stateful and dynamic responses →
  `issues/2026-12-10-mock-expectations-match-only-method-and-a-url-substring-not-the-specified-matchers-lifecycles-and-delays.org`.
- UNSPECIFIED: `GET /__mock__/state`, `push-events`, `push-pty`, `terminal-input`,
  `emit-link-spans`, `account-limits`, `ui-login-code`, `spend-turns`, and the owner-scoped
  reset (covered by the first issue).

### Multi-Participant-Sessions.md

- OK: the `Participant`/`ParticipantKind`/`ParticipantTrust` model, the trusted
  `[from: …]` header, the untrusted `<participant_message>` envelope, body escaping of
  envelope and header look-alikes (`escape_participant_framing`), the ANC-AREQ7 agent tag
  line, leave announcements, the `[from: Manager]` delivery
  (`ah-manager-agent/src/delivery/mod.rs`), `ah session prompt --as/--on-behalf-of`,
  `ah session participants`, and `ah agent command message --await/--category/--advisory`.
- DIFFERS (low): the join announcement omits the authorizer and drive scope →
  `issues/2026-12-10-the-participant-join-announcement-omits-who-authorized-the-participant-and-their-drive-scope.org`.
- DIFFERS (low): the untrusted envelope has no `thread` attribute →
  `issues/2026-12-10-the-untrusted-participant-message-envelope-has-no-thread-attribute.org`.
- DIFFERS (medium): the header role comes from the participant kind, never the org role,
  and a human reply carries no `replying` marker →
  `issues/2026-12-10-attribution-headers-name-the-participant-kind-never-the-persons-resolved-org-role.org`.
- Could not locate: the tenant policy "frame even invited collaborators untrusted" (no
  config key found; medium confidence that it is MISSING; not filed).

### Milestones-Files.md

About 40 requirements are OK: the inline, split-directory and wiki layouts; most schema rules;
the `ah milestone check|complete` gates 2–4; the verification fields; and the Rust range
selector. Sub-agent report (Opus 5.5): 66 requirements examined.

- DIFFERS (high): with no selector, `ah implement` dispatches `blocked`/`superseded` milestones and
  ignores `:depends_on:`; M45 wrongly says it gates →
  `issues/2026-12-10-ah-implement-with-no-selector-dispatches-blocked-and-superseded-milestones-and-ignores-depends-on.org`
- DIFFERS (medium): the TS `M3-M5` range expands numerically →
  `issues/2026-12-10-ah-implement-m3-m5-range-expands-numerically-instead-of-slicing-the-extracted-order.org`
- DIFFERS (medium): the Rust parser ignores tables directly under `* Milestone Groups` →
  `issues/2026-12-10-the-rust-milestone-parser-ignores-milestone-tables-placed-directly-under-milestone-groups.org`
- DIFFERS (medium): the detail pages `ah milestone create` writes fail `document.properties` →
  `issues/2026-12-10-every-detail-page-scaffolded-by-ah-milestone-create-fails-ah-lint.org`
- DIFFERS (medium): completion gate 1 lints only the wiki root →
  `issues/2026-12-10-the-milestone-completion-gate-lints-only-the-wiki-root-never-the-detail-page-of-the-milestone-it-closes.org`
- CONTRADICTS (low): `:executive_summary:`/`:depends_on:` are marked Required but nothing requires them →
  `issues/2026-12-10-milestones-files-marks-executive-summary-and-depends-on-required-but-no-rule-requires-them.org`
- CONTRADICTS + DIFFERS (low): `delivered` passes the lint but fails the gate →
  `issues/2026-12-10-verification-status-delivered-passes-ah-lint-but-the-completion-gate-treats-it-as-not-passing.org`
- CONTRADICTS (low): the `#+PROPERTY:` scope is "anywhere" in one place and "the preamble" in another →
  `issues/2026-12-10-the-property-line-prohibition-is-enforced-only-before-the-first-heading.org`
- CONTRADICTS (low): three ID grammars →
  `issues/2026-12-10-the-milestone-id-grammar-differs-between-milestones-files-prose-the-lint-schema-and-the-parsers.org`
- MISSING (medium): no rejection of duplicate index IDs, an unknown `:current_milestone:` or
  multi-milestone pages →
  `issues/2026-12-10-plan-extraction-accepts-a-duplicate-index-id-an-unknown-current-milestone-and-a-detail-page-with-several-milestones.org`
- DIFFERS (low): `:last_updated:` is shape-only →
  `issues/2026-12-10-milestone-last-updated-is-checked-only-for-shape-so-2026-02-30-lints-clean.org`
- MISSING (low): no test-name prefix check →
  `issues/2026-12-10-the-verification-test-name-prefix-convention-is-never-checked.org`
- DIFFERS (low): a malformed overlay schema fails late →
  `issues/2026-12-10-a-malformed-milestones-schema-overlay-does-not-fail-ah-lint-before-files-are-judged.org`
- DIFFERS (low): the TS oq error omits `oqPath` →
  `issues/2026-12-10-the-typescript-oq-not-found-error-does-not-name-the-oqpath-option.org`
- Claimed by cli-b, not filed: the wiki root status goes stale after `complete` (#47). Addendum
  for its owner: the TS loop's `markStarted` (`ah-lib/loops/milestone-execution.ts`) writes
  `in_progress` to the root stub only, so the mismatch also appears in the opposite direction
  at the start of every `ah implement` run. Also claimed by cli-b: `--no-wiki` help (#49),
  `ah lint --fix` ignored (#29), the Linter Output example (#55).
- Already recorded: an approval outlives later commits (2026-11-29); `--run-tests` runs nothing
  (2026-11-29); the native planning strategy skips the gate (2026-11-29).
- UNSPECIFIED: `ah milestone announce`; the `ah lint --status-gate` output format; `ah lint
  --format json`; the prohibited-section message cites a non-existent `Status-Files.md`;
  `create` writes `:status: active` into `* Document` and `:complexity: medium` into detail
  pages; `.justfile` and JS `suite`/`bench` are accepted; the Rust default selection admits a
  `pending` status.
- Could not check: whether packaged runtimes ship `oq` (needs builds); `:requires:` placement
  (belongs to other specs).

### Manager-Agent.md part 1 (lines 1–1402: Summary, Goals, FM-AREQ fleet management)

About 30 OK and about 8 PLANNED (☐ / `planned` milestones FM3, FM5, FM6, FM8–FM10). Sub-agent
report (Opus 5.5).

- DIFFERS (medium): settling a conversation ignores open feedback requests (FM-AREQ46) →
  `issues/2026-12-10-settling-a-manager-conversation-is-not-refused-while-a-feedback-request-in-it-is-open.org`
- CONTRADICTS + DIFFERS (medium): FM-AREQ7 (logs and diffs via the CLI) vs the FM-AREQ52 allowlist; 403
  today. This needs an operator decision →
  `issues/2026-12-10-a-manager-cannot-read-a-sessions-logs-or-diffs-because-its-token-allowlist-refuses-them.org`
- DIFFERS (medium): fresh-spawn Manager sessions have no fixed MCP servers (FM-AREQ38) →
  `issues/2026-12-10-fresh-spawn-manager-sessions-start-without-fixed-mcp-servers-and-no-agent-is-refused-for-lacking-one.org`
- DIFFERS (low): `conversation-kickoff-turns` is read from the ENV only →
  `issues/2026-12-10-manager-conversation-kickoff-turns-is-read-only-from-the-environment-so-the-config-key-and-flag-are-ignored.org`
- DIFFERS (low): the stuck flag ignores pending approvals (FM-AREQ42) →
  `issues/2026-12-10-the-areq-stuck-flag-ignores-a-citing-plan-or-spec-change-that-waits-on-operator-approval.org`
- DIFFERS (low): `ah-lib/agents/Manager-Agent.md` still describes a canonical session (FM-AREQ23/25) →
  `issues/2026-12-10-the-managers-shared-prompt-still-describes-a-long-lived-canonical-session-fed-by-notification-deltas.org`
- MISSING (low): a change of approval policy is not journaled (FM-AREQ50) →
  `issues/2026-12-10-a-change-of-the-areq-approval-policy-is-not-recorded-in-a-manager-journal-entry.org`
- Already recorded: the autonomy doc is not in the seed (2026-11-14); session rewind/transcript are
  unbuilt (2026-11-24); AREQ id collisions (2026-12-04). Claimed by cli-b: conversation start writes
  no journal entry; areq writes are accepted from any session; propose pushes nothing without a
  landing-queue handle. Tracked by planned milestones: FM-AREQ28/29 (FM5), FM-AREQ48 (FM17).
- UNSPECIFIED: `ah agent areq land`/`show`/`withdraw`; `ah agent conversation list --state`;
  `--message-file`; a busy conversation turn answered by a one-off fork; AREQ reads refused on a
  multi-tenant hub.
- Could not check: FM-AREQ11 and FM-AREQ15 (cross-cutting); FM-AREQ9/12/17/18/20/21 (other specs);
  FM-AREQ32..37 (live-run observations); whether agy's ACP home already excludes user MCP servers.

### Managed-Agent-Sandbox-Executor.md

- PLANNED: everything except the experimental flag (status ☐, Discovery PoC; tracks MS1–MS6).
  No `ah-managed-sandbox` crate, `sandbox-attach` handler or `inject-into-parent` command
  exists, as the status says.
- MISSING (low): the experimental flag `--experimental-features managed-sandbox` is marked ✓, but
  `ExperimentalFeature` has no such variant, and §Implementation points at unrelated code →
  `issues/2026-12-10-managed-agent-sandbox-executor-marks-a-managed-sandbox-experimental-flag-implemented-that-no-code-accepts.org`

### Manager-Agent-Invocations.md

- OK: every non-☐ template exists in `ah-lib/agents/manager/` (New-Task-Triage, Heartbeat-Decision,
  Answer-Implementer-Question, Channel-Message, Personal-Assistant-Message, Feedback-Recommendation,
  plus Draft-Answer, Distill-Operator-Message, Conversation-Kickoff, Summarize-Conversation and
  Executive-Trajectory-Review). The mode prompts are `ah-lib/workflows/manager-{transparent,opaque}-mode.md`.
  The prompt assembler (`ah-manager-agent/src/decision/prompt.rs`) refuses an unfilled `{{VAR}}`.
  Heartbeat and Answer variables match the spec's injected-context lists (`AUTONOMY_BIAS`,
  `OPERATOR_RESPONSE_LATENCY`, `CONCURRENT_USER_SESSIONS`, `RECOMMENDATION`, …). Channel-Message
  carries `WORKSPACE_ID` and `WORKSPACE_PROJECT_SUMMARY`.
- PLANNED (☐, no template): Refresh-Executive-Summary, Write-Executive-Turn-Summary, Initiative-Intake,
  Fleet-Wake, Resume-Stale-Conversation; the evaluation prompt.
- DIFFERS (medium): `RESEARCH_TOOLS` renders empty, and no research budget or timing is injected →
  `issues/2026-12-10-the-feedback-recommendation-prompt-renders-its-research-tools-empty-and-injects-no-research-budget.org`
- CONTRADICTS (low): stale-conversation resumption and the in-prefix index plan rely on the retired
  canonical session; the kick-off row is ☐ though built →
  `issues/2026-12-10-manager-agent-invocations-still-resumes-stale-conversations-by-forking-the-retired-canonical-manager-session.org`
- Not checked: whether New-Task-Triage's `TASK_DESCRIPTION`/`RELEVANT_CONTEXT`/`MODE_PROMPT` are
  filled on a real triage path. `prompt.rs` renders them empty for the decision situations, and
  the triage caller was not traced.

## Could not check

- Multi-OS-Testing.md Stage 3–6 timings (30 s probe, 1 s timeout, 3 failures) and the Mutagen
  project lifecycle were not traced end to end. Only their presence in `ah-connectivity`
  and `ah-fleet-orchestrator` was confirmed.

