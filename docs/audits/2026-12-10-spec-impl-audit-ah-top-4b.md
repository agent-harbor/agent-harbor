# Spec-vs-implementation audit: ah-top-4b (specs/G*.md, specs/H*.md), 2026-12-10

Session `xps-nixos:audit-ah-top-4b@audit-mgr`. Audited at `origin/agents` =
`180492580f716245a328e52dc36e073875986312` (cited `@180492580f`). Method: code
reading and `rg` over the tip's tree; nothing was built or run. Each finding was
de-duplicated against `issues/`, the spec's open items, and audit-mgr's claim ledger.

Classifications: IMPLEMENTED, DIFFERS, MISSING, UNSPECIFIED, CONTRADICTS.
Only DIFFERS / MISSING / CONTRADICTS (and UNSPECIFIED that matters) are listed below.

## Totals

9 of 9 specs audited. Requirements: 272 implemented / 31 differ / 46 missing (most marked planned by their
own spec) / 7 unspecified / 13 contradict. 28 provisional issues filed, 4 of them security findings (reported to
audit-mgr). Rechecked at `origin/agents` = `3f2dea326c` before the last batch: no audited spec or code path
had changed.

## Sections

| Spec | Lines | Status | impl / differs / missing / unspec / contradicts | Issues filed |
|---|---|---|---|---|
| specs/Glossary.md | 1197 | done | 30 / 9 / 2 / 1 / 4 | see findings |
| specs/Graph-Workflows.md | 1623 | done | 44 / 4 / 4 / 1 / 1 | see findings |
| specs/Halt-Discovery.md | 730 | done | 37 / 3 / 3 / 0 / 1 | see findings |
| specs/Halt-Mechanisms.md | 231 | done | 49 / 0 / 0 / 0 / 0 | none |
| specs/Handling-AH-URL-Scheme.md | 1113 | done | 19 / 8 / 3 / 2 / 2 | see findings |
| specs/Hard-Credential-Enrollment-and-Transfer.md | 577 | done | 27 / 1 / 1 / 1 / 2 | see findings |
| specs/Hosted-Tenant-Isolation.md | 2095 | done | 24 / 4 / 6 / 0 / 2 | see findings |
| specs/Hub-Synced-Session-Search.md | 1370 | done | 42 / 2 / 9 (all planned) / 1 / 1 | see findings |
| specs/Hub-Trust.md | 176 | done | 0 / 0 / 18 (all spec-marked proposed) / 1 / 0 | none |

## Findings

### specs/Halt-Mechanisms.md

All IMPLEMENTED. The 44 catalogue rows match `HALT_MECHANISMS` in
`crates/ah-hang-diag/src/halt_mechanisms.rs`, in the same order, and that file's
tests read the spec out of the tree (`the_spec_and_the_code_list_the_same_mechanisms`,
`every_closed_detector_vocabulary_is_catalogued_exactly_once`, `ids_are_well_formed_and_unique`,
`silence_classes_are_not_mechanisms`). `VerdictReport::validate`
(`crates/ah-tui/src/silence_investigation.rs`) refuses a `known` verdict whose ID is
not catalogued, refuses `silence.*` with a hint, and refuses a mechanism on any other
verdict. Every `provider.` ID has a provider error code that
`crates/llm-api-proxy/src/overload.rs` recognises and does not absorb (`policy_rejection` covers
`cyber_policy`). Not checked here: "duplicate folding keys on the ID" is a rule
for the investigation's issue filing, which is covered with Halt-Discovery.md.

### specs/Hard-Credential-Enrollment-and-Transfer.md

Checked: the §1.2 descriptor and capability table (`login_capabilities_for`, `crates/ah-rest-server/src/handlers/login.rs`),
the §1.4 contract, the intent and progress sidecars (`login-enrollment-{id}.json`,
`login-enrollment-progress-{id}.json`), the §1.5.1 driver rules (`validate_provider_scope`,
`check_window_policy`, the TOTP SHA-1/6/30 profile, consumption and retries), the §1.5.2 status route
and its owner scoping (`get_login_enrollment`), `enrollment-vm.ts`, the push/pull/sync flags (`sync.rs`), and the M20 import surface.

| Requirement | Class | Where | Issue |
|---|---|---|---|
| §1.2 control 9: serve `keepSignedIn` unavailable and refuse hard-factor enrollment/transfer while the threat model's gate is unmet | MISSING | `login_capabilities_for` is pure, with no gate | DUP: `issues/2026-11-30-the-login-capabilities-endpoint-offers-hard-factors-without-checking-the-threat-models-gate-before-hard-credentials.org` |
| §1.3/§1.4/§1.6: keep-signed-in sets `StoredFactors`; `LoginAutonomy` has no `PlusEmail` and "maps 1:1" onto `AutonomyLevel`, which has one; the email channel needs `PlusEmail`, and the WebUI sends `stored_factors` with `enroll:[email_channel]` when "unattended" is unchecked | CONTRADICTS | spec §1.3, §1.4; `credentials-page-vm.ts` `confirmConsent`; `email_link.rs` `autonomy_permits` | `issues/2026-12-10-an-email-channel-enrolled-under-the-stored-factors-autonomy-the-hard-credential-spec-names-can-never-be-used.org` |
| § Implementation Status / § Planned Changes mark the M20 import and M23 forwarding as ☐ although they partly shipped; §1.1/§1.5/§1.6 name a `browser-session` vault object that §2.3 says does not exist, and a `claude setup-token` via `ah browser` mint that M20 replaced | CONTRADICTS | spec vs `import_browser.rs`, M20/M23 | `issues/2026-12-10-the-hard-credential-spec-lists-shipped-browser-import-as-planned-and-names-a-browser-session-vault-object-it-also-says-does-not-exist.org` |
| §1.3 "Allow unattended & scheduled runs" checkbox: the spec never says which autonomy it selects (code: `defaultAutonomy` vs `stored_factors`) | UNSPECIFIED | `confirmConsent` | folded into the PlusEmail issue |
| §1.5.2: the command is shown only if exactly `ah credentials enroll --request <id>` with a decimal id | DIFFERS (deliberate, harmless) | `enrollment-vm.ts` `COMMAND_PATTERN` accepts `[0-9a-fA-F-]{1,64}` (documented: tolerates a future UUID); no shell text possible | not filed |
| §2.4 `--dry-run` per-credential plan; §2.6 per-push summary audit event | MISSING (acknowledged in the spec's own status/notes) | `sync.rs` | not filed (the spec records them) |

