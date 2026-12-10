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

## Could not check

- Multi-OS-Testing.md Stage 3–6 timings (30 s probe, 1 s timeout, 3 failures) and the Mutagen
  project lifecycle were not traced end to end. Only their presence in `ah-connectivity`
  and `ah-fleet-orchestrator` was confirmed.

