# Spec/implementation audit ah-top-8: the `specs/R*.md` specs (2026-12-10)

<!-- cspell:ignore RLPG RSCI runningagent sandboxs -->

The audit ran under the 2026-12-10 audit campaign (`audit-ah-top-8`).
It read the specs and the code, and ran no builds and no tests. Six auditors each took a group of
specs, read them at `agents` 421bab188b and classified every requirement. Each finding was then
re-checked at `agents` 56b0a9b1b7 before filing. Every file the issues cite is unchanged between
those two shas, or its cited lines still hold. The issues cite the tip, 56b0a9b1b7.

Classes: OK (implemented as specified), DIFFERS, MISSING, UNSPECIFIED (behaviour that matters but no
spec states), CONTRADICTS (the spec contradicts itself or another spec). A finding already recorded
in `issues/` or planned in a milestone was not filed again; the table names where it is recorded.

## Sections audited (19 of 19)

| Spec                                            | Lines | Result                                                                 |
| ----------------------------------------------- | ----- | ---------------------------------------------------------------------- |
| Remote-LLM-Proxy.md                             | 1272  | 1 new (CONTRADICTS); rest OK or already recorded                       |
| Remote-LLM-Proxy-Launch.md                      | 1557  | 0 new; gaps already recorded or planned (RLPG-M2)                      |
| Remote-LLM-Proxy-Trust.md                       | 1965  | 3 new (1 DIFFERS, 2 CONTRADICTS)                                       |
| Remote-LLM-Proxy-Usage-Metrics.md               | 294   | 1 new (CONTRADICTS, stale status)                                      |
| Remote-LLM-Proxy-Cursor.md                      | 298   | 1 new (DIFFERS)                                                        |
| Remote-LLM-Proxy-Account-Selection.md           | 1509  | 1 new (CONTRADICTS, status markers); code gaps planned (ABG-M1)        |
| Remote-LLM-Proxy-Coverage.md                    | 1094  | OK (all evidence symbols except one renamed one exist)                 |
| Remote-LLM-Proxy-Held-Logins.md                 | 660   | OK; one error code missing from its failure table (not filed)          |
| Remote-LLM-Proxy-Held-Login-Custody.md          | 914   | 2 new (1 CONTRADICTS, 1 DIFFERS); handover ids planned (RLPG-M5)       |
| Remote-LLM-Proxy-Google-Logins.md               | 648   | 0 new; replay after 401 already recorded                               |
| Remote-LLM-Proxy-Placeholder-Logins.md          | 569   | OK                                                                     |
| Remote-LLM-Proxy-Goose-Qwen-Copilot.md          | 419   | 0 new; gaps planned (RLPG-M1, M4)                                      |
| Repository-State-Fetcher.md                     | 1574  | 2 new (UNSPECIFIED; one is a security record held until its fix lands) |
| Repository-Layout.md                            | 656   | 0 new; crate inventory already recorded                                |
| ReproOS-Integration.md                          | 100   | OK                                                                     |
| Remote-Mode.md                                  | 426   | 1 new (CONTRADICTS); federation gaps planned (FRD M4-M6, RLPG-M3)      |
| Remote-Test-Execution.md                        | 328   | 0 new; spec is proposed, nothing implemented (FES milestones)          |
| Restricted-Sessions-and-Credential-Isolation.md | 364   | 0 new; draft spec, planned (RSCI M1-M6)                                |
| RunningAgent.md                                 | 315   | 1 new (CONTRADICTS)                                                    |

## Findings filed (13)

| #   | Spec §                                                                 | Class       | Severity | Issue                                                                                                                               |
| --- | ---------------------------------------------------------------------- | ----------- | -------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| 1   | —                                                                      | —           | —        | a security record held until its fix lands                                                                                          |
| 2   | Repository-State-Fetcher § Daemon-owned mirrors (gc)                   | UNSPECIFIED | medium   | `issues/2026-12-10-a-daemon-owned-mirrors-gc-is-killed-with-sigkill-at-the-probe-timeout-so-a-large-mirror-is-never-maintained.org` |
| 3   | —                                                                      | —           | —        | a security record held until its fix lands                                                                                          |
| 4   | RunningAgent § Status, § hybrid ACP item 3                             | CONTRADICTS | medium   | `issues/2026-12-10-runningagent-md-says-implemented-while-model-and-keystroke-inputs-are-only-logged-and-answered-accepted.org`     |
| 5   | Cursor § Login accounts (Q46)                                          | DIFFERS     | low      | `issues/2026-12-10-a-cursor-logins-expiry-is-checked-only-when-a-connection-opens.org`                                              |
| 6   | Custody § Sync (`held_accounts` state)                                 | DIFFERS     | low      | `issues/2026-12-10-held-accounts-never-report-the-specified-refreshing-state.org`                                                   |
| 7   | Custody § Taking custody vs Held-Logins § Scope                        | CONTRADICTS | low      | `issues/2026-12-10-custody-spec-says-only-codex-and-grok-logins-are-held-but-amp-and-claude-logins-are-held-too.org`                |
| 8   | Remote-LLM-Proxy § Routes vs Account-Selection (health `capabilities`) | CONTRADICTS | low      | `issues/2026-12-10-the-public-serve-remote-health-answer-carries-capabilities-the-admin-surface-spec-says-it-does-not.org`          |
| 9   | Trust § Device authentication (Q29) vs CLI/server.md `--rest-tls-dir`  | CONTRADICTS | low      | `issues/2026-12-10-the-trust-spec-says-the-server-never-terminates-tls-but-it-serves-https-with-rest-tls-dir.org`                   |
| 10  | Trust § Installation hooks vs Packaging PKG-AREQ10                     | CONTRADICTS | low      | `issues/2026-12-10-the-trust-specs-installation-hooks-name-a-homebrew-formula-that-pkg-areq10-retired.org`                          |
| 11  | Usage-Metrics status header                                            | CONTRADICTS | low      | `issues/2026-12-10-usage-metrics-spec-still-says-proposed-and-unimplemented-though-ews12-exports-every-family.org`                  |
| 12  | Account-Selection step 4 / status markers                              | CONTRADICTS | low      | `issues/2026-12-10-account-selection-spec-marks-burn-hint-implemented-and-built-behaviour-proposed.org`                             |
| 13  | Remote-Mode § 4 vs § 3.5, Configuration.md                             | CONTRADICTS | low      | `issues/2026-12-10-remote-mode-section-4-says-remote-server-is-gone-and-direct-attach-uses-sse-while-both-are-otherwise.org`        |

Totals of new findings: 3 DIFFERS, 0 MISSING, 2 UNSPECIFIED, 8 CONTRADICTS.

## Already recorded or planned (not filed again)

- `--admin-auth none` serves `/status` and `/metrics` on the public listener:
  `issues/2026-11-29-admin-auth-none-meant-for-a-loopback-scrape-listener-also-serves-status-and-metrics-unauthenticated-on-the-public-serve-remote-listener.org`.
- RLP-AREQ8 (Luna fallback): `issues/2026-11-14-the-proxy-passes-codex-s-luna-reserve-header-before-every-account-is-exhausted.org`.
- RLP-AREQ6 (Goose/Qwen restricted by policy): RLPG-M4. Launch: host-loopback relays require the
  session key: RLPG-M2. Launch Q93 address narrowing: `issues/2026-12-04-the-sandbox-narrows-only-the-proxy-address-ah-resolved-to-its-port-while-addresses-the-sandboxs-resolver-admits-for-the-same-name-stay-open-on-every-port.org`.
  Q104 tunnel log silent past 4 MiB: `issues/2026-11-30-the-relay-tunnel-log-stops-recording-opened-tunnels-at-4-mib-without-saying-so.org`.
  ACP server launch without account selection: `issues/2026-11-12-an-acp-server-launch-runs-its-agent-without-account-selection.org`.
- Trust: device-token renewal and revocation code: RLPG-M8. Device CA key on a named FIFO instead of
  an anonymous pipe (the spec text near the key hand-off is also garbled):
  `issues/2026-12-04-ah-hands-the-device-ca-key-to-the-local-proxy-on-a-named-pipe-any-same-user-process-can-open-and-read-first.org`. Q30 macOS Go verifier test: RLPG-M7.
- Usage-Metrics RUM-AREQ2 (overload retries): `issues/2026-11-24-the-remote-proxy-usage-metrics-do-not-count-the-codex-overload-retries.org`.
- Account-Selection `forked_from` and the affinity write order: ABG-M1. Wait-out park:
  `issues/2026-11-30-rar-areq8s-park-until-reset-is-delivered-neither-in-remote-mode-nor-for-daemon-executed-tasks-while-its-sections-are-marked-implemented.org`.
- Custody `handover_id` in the seal: RLPG-M5. Google one replay after a refreshed 401:
  `issues/2026-11-29-a-google-login-401-the-proxy-refreshes-is-passed-on-to-agy-and-gemini-cli-which-never-retry-it.org`.
  Goose-Qwen alternate fit: RLPG-M1; Q42 Cloud Code allowlist: RLPG-M6.
- Repository-Layout crate inventory: `issues/2026-11-19-repository-layout-crate-inventory-says-199-crates-cargo-toml-lists-245.org`.
- Remote-Mode ambiguous session id: RLPG-M3; dashboard, federated search and list: FRD M4-M6.
- Remote-Test-Execution: FES-M0, FES-M7+. Restricted Sessions: RSCI M1-M6. RunningAgent durable
  stream and idempotency: RunningAgent M0-M2.

## Minor, not filed

- RLP-AREQ7 status "✗ Not met" is stale (ORT1, ORT2 completed; infra deploy pending).
- RSF Implementation Status: the badge periodic merge row still ☐ (Badges M6 done); VCS activity metrics called planned (VAM-M1 done).
- Coverage: `endpoint_key_config` renamed; E10 still names the lifted agy-on-macOS refusal.
- Held-Logins failure table omits `remote_proxy_held_credential_trusted_device_required` (defined in other specs).
- Remote-Test-Execution § Reuse names a certificate reference that `test-finished` does not carry (proposed spec).
- `serve-remote` accepts the admin token on `Proxy-Authorization` on any listener (spec: proxy port only).

## Not checked

- Anything that needs running: no builds, no tests. Runtime claims in the issues are read from code and marked so.
- macOS- and Windows-only code (Keychain access lists, Seatbelt, pipe ACLs) was read only lightly; the specs mark most of it unverified on a Mac.
- RLP Key Integration Tests were not traced one by one; Coverage's agent matrix was spot-checked by its evidence symbols.
- Held-Login-Custody handover sealing (`wrap_to_recipient`), `device enroll` of a copied vault (Q49), CRED-AREQ13 passphrase file.
- RSF offline-verdict state machine, per-host concurrency limit, server-side `NetworkOnly` broker, Windows lock and priority code.
- Grafana dashboards and alerts (infra repository).
- The issue archive (deleted issues) was not searched: whole-history searches were out of scope. Dedup used the current `issues/`, `milestones/` and the cross-session claims ledger.
- A possible lost update between the proxy's `record_outcome` and a concurrent `ah credentials reauth` (both rewrite `accounts.toml`) was noticed but not established.
