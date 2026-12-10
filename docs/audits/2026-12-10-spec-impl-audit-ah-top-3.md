# Spec vs implementation audit: `specs/D*–E*` (2026-12-10, ah-top-3)

<!-- cspell:ignore DFPD unredacted defences -->

> **Status:** Evidence. Findings come from reading specs, code and tests at
> `origin/agents`; nothing was built or run. Each finding is an issue under
> `issues/`. Other audits use this ledger to avoid repeating the work.

- **Scope:** the top-level `specs/*.md` whose names start with D or E (26 files).
  The `specs/Design-System/` and `specs/Editor-Support/` directories were not
  in scope.
- **Revision:** read at `0abed1535a` and re-checked at `3f2dea326c` (the
  `agents` tip when the issues were filed). No cited spec or code changed
  between the two. Every issue cites `path:line@3f2dea326c`.
- **Method:** one auditor per section. Each requirement was classified as
  OK, DIFFERS, MISSING, UNSPECIFIED, CONTRADICTS, PLANNED (a milestone plans
  it) or ALREADY RECORDED. The coordinator then:
  - re-read the code behind every high or security finding and most medium
    ones;
  - searched `issues/`, the milestones and the cross-session claim ledger
    (`audit-claim`) for duplicates;
  - wrote one issue per defect.
    A few low-severity findings rest on a sub-agent's report alone; their issues
    say so.

## Totals

| Class            | Issues |
| ---------------- | ------ |
| DIFFERS          | 40     |
| MISSING          | 14     |
| UNSPECIFIED      | 8      |
| CONTRADICTS      | 21     |
| **Issues filed** | **83** |

Security-relevant: ECHD-1, DAL-1, ECR-2, ECR-3 and ECHD-2 (high); DAL-3,
EE-1 and EXT-6 (medium); EE-2 (low). ECHD-1, DAL-1, ECR-2 and ECR-3 are held
until their fixes land; so is EXT-6 <!-- 4b: recommended HELD -->.
DAL-4, DAL-7, DAL-13 and EXT-2 (medium) leave a security control unenforced
(payload redaction, revocation, the sandbox tier, disabling an Extension).

<!-- 4b: added by the classification review -->

## Sections

| Section | Specs                                                                                                                                                                        | Approx. OK | Filed |
| ------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------- | ----- |
| S1      | Daemon-Hot-Upgrades, Daemon-Hot-Upgrade-Integration-Test-Design, Database-Promotion-Gates                                                                                    | 58         | 4     |
| S2      | Delegated-Agent-Layer, Design-First-Product-Development, Dev-VM-Sessions (+ smoke procedure), Devcontainer-Forking, Docs-Site-PRD                                            | 41         | 19    |
| S3      | Department-SaaS-Connectors                                                                                                                                                   | 45         | 3     |
| S4      | Durable-Execution-State-and-HA, E2E-Long-Horizon-Testing-Design, E2E-Orchestration-SDK-Testing-Design, E2E-Test-Migration-Report, E2E-Test-Remaining-Work, Enabled-Practices | 38         | 6     |
| S5      | Email-Login-Link-Forwarding, Eye-Tracking                                                                                                                                    | 28         | 4     |
| S6      | Encrypted-Chat-History-Database                                                                                                                                              | 138        | 12    |
| S7      | Execution-Profiles, Executive-Turn-Summary, Executor-Enrollment                                                                                                              | 50         | 14    |
| S8      | Extensions, Extensions-Marketplace-WebUI, External-Conversation-Routing, Existing-VM-Fleet-Setup                                                                             | 63         | 21    |

Clean results:

- Enabled-Practices, Devcontainer-Forking (entirely planned) and
  Durable-Execution-State-and-HA (apart from one stale sentence) had no
  code defects.
- Department-SaaS-Connectors' code matches its spec. Its three issues are
  spec-text defects.

## Findings

| ID      | Class       | Severity         | Finding                                                                                                                                                                                            | Issue                                                                                                                                                        |
| ------- | ----------- | ---------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| DPG-1   | DIFFERS     | medium           | The release-tag migration check is silent when a push renames or deletes the genesis migration (an unregistered flatten passes)                                                                    | [issue](../../issues/2026-12-10-the-release-tag-migration-check-is-silent-when-a-push-renames-or-deletes-the-genesis-migration.org)                          |
| DPG-2   | UNSPECIFIED | medium           | The notification-routing PostgreSQL migrations (`pg-migrations/`) are outside every migration gate, and their runner tracks position only                                                          | [issue](../../issues/2026-12-10-the-notification-routing-postgresql-migrations-are-outside-every-migration-gate.org)                                         |
| DHU-1   | MISSING     | low              | The `daemon.upgrade.*` events and upgrade metrics of Daemon-Hot-Upgrades § Observability are not emitted by any code                                                                               | [issue](../../issues/2026-12-10-the-daemon-upgrade-events-and-metrics-of-the-observability-section-are-not-emitted.org)                                      |
| DHU-2   | CONTRADICTS | low              | Daemon-Hot-Upgrades milestone ids M1-M8 mean different things in the spec and in its milestones file                                                                                               | [issue](../../issues/2026-12-10-daemon-hot-upgrades-milestone-ids-mean-different-things-in-the-spec-and-its-milestones-file.org)                             |
| DAL-1   | MISSING     | high, security   | a security record held until its fix lands                                                                                                                                                         | —                                                                                                                                                            |
| DAL-2   | MISSING     | high             | The delegated-agent draft send-intent state machine (`send_state`) is not implemented, so a failed mark-sent invites a double post                                                                 | [issue](../../issues/2026-12-10-the-delegated-agent-draft-send-intent-state-machine-is-not-implemented-so-a-failed-mark-sent-invites-a-double-post.org)      |
| DAL-3   | UNSPECIFIED | medium, security | `wrap_untrusted_input` does not neutralise a closing tag in the body, so inbound text can break out of the `<untrusted_input>` block                                                               | [issue](../../issues/2026-12-10-wrap-untrusted-input-does-not-neutralise-a-closing-tag-in-the-body-so-inbound-text-can-break-out-of-the-delimiter.org)       |
| DAL-4   | MISSING     | medium           | Delegated-agent self-reflection tools ignore the lookback cap, take no `since/kind/thread_scope`, and return unredacted payloads                                                                   | [issue](../../issues/2026-12-10-delegated-agent-self-reflection-tools-ignore-the-lookback-cap-and-return-unredacted-payloads.org)                            |
| DAL-5   | DIFFERS     | medium           | Delegated-agent `audit_log_level` is never applied when writing, and past retention `Summary` rows are rewritten in place instead of reaped                                                        | [issue](../../issues/2026-12-10-delegated-agent-audit-log-level-is-never-applied-and-summary-rows-are-rewritten-not-reaped.org)                              |
| DAL-6   | MISSING     | medium           | Delegated-agent `SecretRef` secrets (tmpfs mounts and env vars) never reach the sandbox                                                                                                            | [issue](../../issues/2026-12-10-delegated-agent-secretref-secrets-never-reach-the-sandbox.org)                                                               |
| DAL-7   | MISSING     | medium           | Delegated-agent `status` (Paused/Quarantined/Revoked) is inert, and the pause/resume/quarantine endpoints do not exist                                                                             | [issue](../../issues/2026-12-10-delegated-agent-status-is-inert-and-the-pause-resume-quarantine-endpoints-do-not-exist.org)                                  |
| DAL-8   | MISSING     | low              | Delegated-agent monitor-scope sub-endpoints are absent although completed milestone F.7 lists them                                                                                                 | [issue](../../issues/2026-12-10-delegated-agent-monitor-scope-sub-endpoints-are-absent-though-milestone-f7-is-completed.org)                                 |
| DAL-9   | DIFFERS     | medium           | The Delegated-Agent-Layer worked-example JSON is not the wire format, and its `min_author_followers` is silently dropped                                                                           | [issue](../../issues/2026-12-10-the-delegated-agent-spec-worked-example-json-is-not-the-wire-format-and-a-misnamed-follower-floor-is-silently-dropped.org)   |
| DAL-10  | UNSPECIFIED | medium           | Delegated-agent engagement filters fail open when inbound metadata is missing, and the spam check uses `>=` not `>`                                                                                | [issue](../../issues/2026-12-10-delegated-agent-engagement-filters-fail-open-when-inbound-metadata-is-missing.org)                                           |
| DAL-11  | DIFFERS     | low              | The delegated-agent session reaper never frees the workspace directory, and `ephemeral_dirs` are never wiped                                                                                       | [issue](../../issues/2026-12-10-the-delegated-agent-session-reaper-never-frees-the-workspace-directory.org)                                                  |
| DAL-12  | DIFFERS     | low              | A resumed delegated-agent session does not get back its paused TTL                                                                                                                                 | [issue](../../issues/2026-12-10-a-resumed-delegated-agent-session-does-not-get-back-its-paused-ttl.org)                                                      |
| DAL-13  | MISSING     | medium           | Delegated agents have no VM-class sandbox default and no executor placement                                                                                                                        | [issue](../../issues/2026-12-10-delegated-agents-have-no-vm-class-sandbox-default-and-no-executor-placement.org)                                             |
| DAL-14  | DIFFERS     | low              | Delegated-agent cost-budget exhaustion is recorded as `quota_exceeded` with a flag, not `cost_budget_exhausted` and `status` `Paused`                                                              | [issue](../../issues/2026-12-10-delegated-agent-cost-budget-exhaustion-is-recorded-as-quota-exceeded-not-a-paused-status.org)                                |
| DAL-15  | CONTRADICTS | low              | The Delegated-Agent-Layer spec names two audit kinds for an engagement rejection                                                                                                                   | [issue](../../issues/2026-12-10-the-delegated-agent-spec-names-two-audit-kinds-for-an-engagement-rejection.org)                                              |
| DFPD-1  | CONTRADICTS | low              | Design-First-Product-Development says annotation and launcher/tray channels are missing, then that they are built                                                                                  | [issue](../../issues/2026-12-10-design-first-product-development-says-annotation-and-launcher-channels-are-missing-then-built.org)                           |
| DVS-1   | CONTRADICTS | medium           | The Dev-VM-Sessions smoke procedure describes the deleted SSH-tunnel transport                                                                                                                     | [issue](../../issues/2026-12-10-the-dev-vm-sessions-smoke-procedure-describes-the-deleted-ssh-tunnel-transport.org)                                          |
| DOCS-1  | DIFFERS     | medium           | The docs site documents `ah session branch` flags (`--at-turn`, `--prompt`, `--from-snapshot`) that do not exist                                                                                   | [issue](../../issues/2026-12-10-the-docs-site-documents-ah-session-branch-flags-that-do-not-exist.org)                                                       |
| DOCS-2  | DIFFERS     | low              | Two Docs-Site-PRD persona target paths point to pages that do not exist                                                                                                                            | [issue](../../issues/2026-12-10-two-docs-site-prd-persona-target-paths-point-to-pages-that-do-not-exist.org)                                                 |
| SAAS-1  | CONTRADICTS | medium           | The SaaS connectors spec's example manifest is refused by its own validation rules                                                                                                                 | [issue](../../issues/2026-12-10-the-saas-connectors-spec-example-manifest-is-refused-by-its-own-validation-rules.org)                                        |
| SAAS-2  | DIFFERS     | low              | The SaaS connectors spec names the retired REST extras.with field and pre-rename paths                                                                                                             | [issue](../../issues/2026-12-10-the-saas-connectors-spec-names-the-retired-rest-extras-field-and-renamed-paths.org)                                          |
| SAAS-3  | CONTRADICTS | low              | The SaaS connectors spec marks unbuilt sections with the built checkmark                                                                                                                           | [issue](../../issues/2026-12-10-the-saas-connectors-spec-marks-unbuilt-amount-and-approval-scope-sections-with-the-built-checkmark.org)                      |
| DUR-1   | CONTRADICTS | low              | Durable-Execution-State-and-HA §1 still says `ah branch create` skips the ZFS write-ahead intent that M19 added                                                                                    | [issue](../../issues/2026-12-10-durable-execution-spec-section-1-still-says-ah-branch-create-skips-the-zfs-write-ahead-intent.org)                           |
| E2E-1   | MISSING     | medium           | The long-horizon E2E harness is a placeholder, though Task-Executor-Integration M7 is marked completed                                                                                             | [issue](../../issues/2026-12-10-the-long-horizon-e2e-harness-is-a-placeholder-though-task-executor-integration-m7-is-completed.org)                          |
| E2E-2   | DIFFERS     | low              | The long-horizon testing design lists a session-id-to-role map the mock proxy does not have                                                                                                        | [issue](../../issues/2026-12-10-the-long-horizon-testing-design-lists-a-session-id-to-role-map-the-proxy-does-not-have.org)                                  |
| E2E-3   | DIFFERS     | low              | E2E-Orchestration-SDK-Testing-Design still lists three "gaps that must close" that M20 closed                                                                                                      | [issue](../../issues/2026-12-10-the-orchestration-sdk-testing-design-still-lists-three-gaps-that-m20-closed.org)                                             |
| E2E-4   | DIFFERS     | low              | E2E-Test-Remaining-Work reports test infrastructure as done that does not exist                                                                                                                    | [issue](../../issues/2026-12-10-e2e-test-remaining-work-describes-test-infrastructure-that-does-not-exist.org)                                               |
| E2E-5   | CONTRADICTS | low              | E2E-Test-Migration-Report contradicts itself and E2E-Test-Remaining-Work on counts and completion                                                                                                  | [issue](../../issues/2026-12-10-e2e-test-migration-report-contradicts-itself-and-its-companion-report.org)                                                   |
| ELF-1   | CONTRADICTS | low              | Email-Login-Link-Forwarding's Playbook CLI section still calls `--mode agent-interactive` planned, though it is implemented                                                                        | [issue](../../issues/2026-12-10-the-email-login-forwarding-playbook-cli-section-still-calls-agent-interactive-mode-planned.org)                              |
| ELF-2   | CONTRADICTS | low              | Email-Login-Link-Forwarding "Planned Changes" lists the built `ForwardingSetupSession` as not done                                                                                                 | [issue](../../issues/2026-12-10-email-login-forwarding-planned-changes-lists-the-built-forwardingsetupsession-as-not-done.org)                               |
| ELF-3   | UNSPECIFIED | low              | The login-mailbox § Audit lists omit the `activate` operation and the `probe` outcome the handlers write                                                                                           | [issue](../../issues/2026-12-10-the-login-mailbox-audit-lists-omit-the-activate-operation-and-the-probe-outcome.org)                                         |
| EYE-1   | DIFFERS     | low              | The eye-tracking gaze prototype (VUC-E1, ticked) predates three approved Eye-Tracking amendments                                                                                                   | [issue](../../issues/2026-12-10-the-eye-tracking-gaze-prototype-predates-three-approved-spec-amendments.org)                                                 |
| ECHD-1  | DIFFERS     | high, security   | a security record held until its fix lands                                                                                                                                                         | —                                                                                                                                                            |
| ECHD-2  | CONTRADICTS | high, security   | The chat-history threat model says `.ahr` recordings are sealed at rest, but nothing seals them                                                                                                    | [issue](../../issues/2026-12-10-the-chat-history-threat-model-says-ahr-recordings-are-sealed-at-rest-but-nothing-seals-them.org)                             |
| ECHD-3  | DIFFERS     | medium           | The `AHRE` envelope header and AAD in code differ from Encrypted-Chat-History-Database §3.2                                                                                                        | [issue](../../issues/2026-12-10-the-ahre-envelope-header-and-aad-differ-from-the-chat-history-spec.org)                                                      |
| ECHD-4  | CONTRADICTS | medium           | Encrypted-Chat-History-Database §1, §2.1, §4 and §7.1 still describe the retired blind index, `K_fts` and the FTS snapshot                                                                         | [issue](../../issues/2026-12-10-the-chat-history-spec-still-describes-the-retired-blind-index-and-k-fts.org)                                                 |
| ECHD-5  | CONTRADICTS | medium           | Encrypted-Chat-History-Database §6.4/§6.6 describe the removed `backfillThreads` RPC and its 50-conversation chunks                                                                                | [issue](../../issues/2026-12-10-the-chat-history-sync-sections-describe-the-removed-backfillthreads-rpc.org)                                                 |
| ECHD-6  | CONTRADICTS | medium           | Encrypted-Chat-History-Database gives `ah ask` outside an agent shell two different origins (`human` vs `agent_ask`)                                                                               | [issue](../../issues/2026-12-10-the-chat-history-spec-gives-two-origins-for-ah-ask-outside-an-agent-shell.org)                                               |
| ECHD-7  | DIFFERS     | low              | A failed `encrypt-database` conversion leaves `daemon.sqlite` checkpointed and out of WAL mode, not byte-identical                                                                                 | [issue](../../issues/2026-12-10-a-failed-daemon-database-conversion-leaves-the-file-checkpointed-and-out-of-wal-mode-not-byte-identical.org)                 |
| ECHD-8  | DIFFERS     | low              | The daemon-key load warning promises an encryption "at its next start" that SDS-AREQ14 removed                                                                                                     | [issue](../../issues/2026-12-10-the-daemon-key-load-warning-promises-a-conversion-at-next-start-that-sds-areq14-removed.org)                                 |
| ECHD-9  | CONTRADICTS | low              | Encrypted-Chat-History-Database says both that the daemon does not open `history.sqlite` yet and that it does                                                                                      | [issue](../../issues/2026-12-10-the-chat-history-spec-says-both-that-the-daemon-does-and-does-not-open-history-sqlite.org)                                   |
| ECHD-10 | CONTRADICTS | low              | SDS-AREQ13 says the code defines no FTS snapshot, but `save_fts_snapshot` and the `ftsSnapshotDocuments` key remain                                                                                | [issue](../../issues/2026-12-10-sds-areq13-says-the-code-defines-no-fts-snapshot-but-save-fts-snapshot-and-its-json-key-remain.org)                          |
| ECHD-11 | DIFFERS     | low              | Encrypted-Chat-History-Database §7.1 lists `snake_case` response fields, but the wire uses camelCase and different detail fields                                                                   | [issue](../../issues/2026-12-10-the-chat-history-rest-section-lists-snake-case-fields-the-wire-sends-in-camelcase.org)                                       |
| ECHD-12 | UNSPECIFIED | low              | Chat-history session detail falls back to a task-id/conversation-id scan of only the 500 newest sessions                                                                                           | [issue](../../issues/2026-12-10-chat-history-session-detail-falls-back-to-a-scan-of-only-the-500-newest-sessions.org)                                        |
| EP-1    | UNSPECIFIED | low              | Execution profiles have a `data-sources` grant field (merge: intersect) that the Execution-Profiles schema table does not list                                                                     | [issue](../../issues/2026-12-10-execution-profiles-have-a-data-sources-grant-field-the-profile-schema-table-does-not-list.org)                               |
| ETS-1   | DIFFERS     | medium           | The activity view's "Save as default" writes the numbered `ui.activity.verbosity` setting, not `ui.activity.style`                                                                                 | [issue](../../issues/2026-12-10-save-as-default-writes-the-numbered-verbosity-setting-not-ui-activity-style.org)                                             |
| ETS-2   | DIFFERS     | medium           | The Compact activity style folds a failed call (and time gaps) into a tool group                                                                                                                   | [issue](../../issues/2026-12-10-compact-style-folds-a-failed-call-and-time-gaps-into-a-tool-group.org)                                                       |
| ETS-3   | DIFFERS     | low              | `Alt+V` cycles the activity style only in the GUI view, not from any view                                                                                                                          | [issue](../../issues/2026-12-10-alt-v-cycles-the-activity-style-only-in-the-gui-view.org)                                                                    |
| ETS-4   | DIFFERS     | medium           | The Executive style summarizes each finished turn and leaves the live turn expanded, unlike ETS-AREQ1/AREQ9                                                                                        | [issue](../../issues/2026-12-10-executive-style-summarizes-every-finished-turn-instead-of-the-last-message-and-a-work-line.org)                              |
| ETS-5   | DIFFERS     | low              | The Executive expand row has no work line, the wrong label, and no closing row                                                                                                                     | [issue](../../issues/2026-12-10-the-executive-expand-row-has-no-work-line-and-no-closing-row.org)                                                            |
| ETS-6   | DIFFERS     | low              | Executive-Turn-Summary's status line says the placeholder writes closing prose; it builds a facts-only summary                                                                                     | [issue](../../issues/2026-12-10-the-executive-turn-summary-status-line-misdescribes-the-placeholder-summary.org)                                             |
| ETS-7   | CONTRADICTS | low              | ETS-AREQ1 ("searched N times") and FST-B-18 ("searched N patterns") word the search count differently                                                                                              | [issue](../../issues/2026-12-10-executive-turn-summary-and-fst-b-18-word-the-search-count-differently.org)                                                   |
| ETS-8   | CONTRADICTS | low              | ETS-AREQ2 (brand-tinted) and FST-B-43 (text 9%, accent 14% when shown) give the style box different tints                                                                                          | [issue](../../issues/2026-12-10-executive-turn-summary-and-fst-b-43-give-the-style-box-different-tints.org)                                                  |
| EE-1    | MISSING     | medium, security | Cloud instance-identity enrollment issues an SVID for whatever tenant the signed document names, without binding it to an AH-provisioned VM                                                        | [issue](../../issues/2026-12-10-cloud-instance-identity-enrollment-issues-an-svid-for-the-tenant-the-document-names-without-binding-to-a-provisioned-vm.org) |
| EE-2    | DIFFERS     | low, security    | On Windows the daemon-equivalent-account refusal skips the control-pipe connect check                                                                                                              | [issue](../../issues/2026-12-10-on-windows-the-daemon-equivalent-account-refusal-skips-the-control-pipe-connect-check.org)                                   |
| EE-3    | DIFFERS     | medium           | The default enrollment name is the server URL's host only, so servers that differ by port or path share one enrollment row                                                                         | [issue](../../issues/2026-12-10-the-default-enrollment-name-is-the-server-host-only-so-servers-differing-by-port-or-path-collide.org)                        |
| EE-4    | DIFFERS     | low              | `ah login` subcommands take a per-invocation `--state-dir` / `--control-socket` that Executor-Enrollment §2.2 says should not exist                                                                | [issue](../../issues/2026-12-10-ah-login-subcommands-take-a-per-invocation-state-dir-the-enrollment-spec-says-should-not-exist.org)                          |
| EE-5    | UNSPECIFIED | low              | The daemon binds an `enrollment-router.sock` that Executor-Enrollment's socket and permission table does not list                                                                                  | [issue](../../issues/2026-12-10-the-daemon-binds-an-enrollment-router-socket-the-enrollment-socket-table-does-not-list.org)                                  |
| EXT-1   | DIFFERS     | medium           | Extension grants and per-plugin update policies live at other config paths than Extensions.md says (and the spec disagrees with itself)                                                            | [issue](../../issues/2026-12-10-extension-grants-and-per-plugin-update-policies-live-at-other-config-paths-than-extensions-md-says.org)                      |
| EXT-2   | DIFFERS     | medium           | `ah extensions add/remove` (CLI and REST) edit the `[extensions] default` array, not `extensions.<name>.enabled`, so `remove` does not disable an enabled Extension                                | [issue](../../issues/2026-12-10-ah-extensions-add-and-remove-edit-the-default-array-not-the-enabled-key-so-remove-does-not-disable.org)                      |
| EXT-3   | DIFFERS     | medium           | The marketplace registry env var is `AH_EXTRAS_MARKETPLACE`; the documented `AH_EXTENSIONS_MARKETPLACE` (and `extensions.marketplace` key) do nothing                                              | [issue](../../issues/2026-12-10-the-marketplace-registry-env-var-is-ah-extras-marketplace-and-the-documented-ah-extensions-marketplace-does-nothing.org)     |
| EXT-4   | CONTRADICTS | low              | Extensions.md says the monotonic floor was replaced by pins, and also that it still refuses launches                                                                                               | [issue](../../issues/2026-12-10-extensions-md-says-the-monotonic-floor-was-replaced-by-pins-and-also-that-it-refuses-launches.org)                           |
| EXT-5   | CONTRADICTS | low              | The Extensions.md status banner says it plans an unbuilt feature; EX0-EX17 are completed                                                                                                           | [issue](../../issues/2026-12-10-the-extensions-spec-status-banner-says-it-plans-an-unbuilt-feature.org)                                                      |
| EXT-6   | UNSPECIFIED | medium, security | a security record held until its fix lands <!-- 4b: recommended HELD -->                                                                                                                           | —                                                                                                                                                            |
| MW-1    | MISSING     | high             | There is no `PUT /api/v1/extensions/{name}/options` route and no schema-driven options editor in the WebUI                                                                                         | [issue](../../issues/2026-12-10-there-is-no-put-extension-options-route-and-no-schema-driven-options-editor.org)                                             |
| MW-2    | DIFFERS     | high             | The WebUI extension scope pickers offer workspace and repo scopes but never send `workspaceId` / `repoId`, so the server answers 400                                                               | [issue](../../issues/2026-12-10-the-webui-extension-scope-pickers-never-send-workspace-or-repo-ids.org)                                                      |
| MW-3    | MISSING     | medium           | The Extensions marketplace has no detail page, search, filters, tier badge or paid call to action                                                                                                  | [issue](../../issues/2026-12-10-the-extensions-marketplace-has-no-detail-page-search-filters-tier-badge-or-paid-call-to-action.org)                          |
| MW-4    | DIFFERS     | low              | Extensions-Marketplace-WebUI names a stale install endpoint, and API.md a `tenant` scope the server refuses                                                                                        | [issue](../../issues/2026-12-10-extensions-marketplace-webui-names-a-stale-install-endpoint-and-api-md-a-tenant-scope.org)                                   |
| ECR-1   | MISSING     | high             | Group-chat `/connect` Flow B always answers "No workspaces available" in production                                                                                                                | [issue](../../issues/2026-12-10-group-chat-connect-flow-b-always-answers-no-workspaces-available-in-production.org)                                          |
| ECR-2   | DIFFERS     | high, security   | a security record held until its fix lands                                                                                                                                                         | —                                                                                                                                                            |
| ECR-3   | DIFFERS     | high, security   | a security record held until its fix lands                                                                                                                                                         | —                                                                                                                                                            |
| ECR-4   | DIFFERS     | low              | Chat onboarding wire shapes differ from External-Conversation-Routing (`org_id` vs `tenant_id`, numeric `expires_at`)                                                                              | [issue](../../issues/2026-12-10-chat-onboarding-wire-shapes-differ-from-external-conversation-routing.org)                                                   |
| ECR-5   | CONTRADICTS | low              | External-Conversation-Routing calls the group-chat branch future work, but it shipped                                                                                                              | [issue](../../issues/2026-12-10-external-conversation-routing-calls-the-shipped-group-branch-future-work.org)                                                |
| VF-1    | MISSING     | high             | The fleet orchestrator's Sync stage is a placeholder that always succeeds, so `sync`, `build` and `full` move no files                                                                             | [issue](../../issues/2026-12-10-the-fleet-orchestrator-sync-stage-is-a-placeholder-that-always-succeeds.org)                                                 |
| VF-2    | DIFFERS     | high             | VM provisioning's fleet-enrollment step runs `ah-followerd enroll` / `status`, which do not exist                                                                                                  | [issue](../../issues/2026-12-10-vm-provisioning-fleet-enrollment-runs-ah-followerd-subcommands-that-do-not-exist.org)                                        |
| VF-3    | DIFFERS     | medium           | `ah-vm-provision setup --step X` validates the name, then runs every step                                                                                                                          | [issue](../../issues/2026-12-10-ah-vm-provision-setup-step-validates-the-step-name-then-runs-every-step.org)                                                 |
| VF-4    | DIFFERS     | medium           | `ah-fleet-orchestrator test` neither syncs nor builds, and runs the command in $HOME instead of the workspace                                                                                      | [issue](../../issues/2026-12-10-ah-fleet-orchestrator-test-neither-syncs-nor-builds-and-runs-in-home.org)                                                    |
| VF-5    | DIFFERS     | medium           | The fleet tools use three incompatible config schemas, and none loads the spec's `fleet.toml`                                                                                                      | [issue](../../issues/2026-12-10-the-fleet-tools-use-three-incompatible-config-schemas-and-none-loads-the-spec-fleet-toml.org)                                |
| VF-6    | DIFFERS     | low              | Existing-VM-Fleet-Setup minor differences: per-VM `build-command` ignored, no `ah-mutagen-sync build --host`, no `[[remote-hosts]]` types, `full`/`verify` semantics, crate name, rsync vs Mutagen | [issue](../../issues/2026-12-10-existing-vm-fleet-setup-minor-differences-build-command-override-build-host-remote-hosts-types-and-names.org)                |

## Already recorded or planned (not filed)

**Already recorded**

- Department-SaaS-Connectors: 9 items, in `issues/` or the spec's
  "Inconsistencies found" list, for example the OAuth `--client-id` hints and
  the per-tenant host template.
- Encrypted-Chat-History-Database: 8 items, for example:
  - the key loader deletes a legacy key file;
  - the AAD does not bind `session_kind`;
  - the 41 GB of legacy tables;
  - the Windows Credential Manager is reachable from the sandbox.
- Executor-Enrollment:
  - an operator `--bootstrap-token` over an existing identity
    (`issues/2026-11-02-enroll-install-unless-enrolled-treats-an-expired-svid-as-a-live-identity.org`);
  - a security item ah-top-2 claimed. <!-- 4b: neutralized; ah-top-2's record is not on agents or collect-1210-4 -->
- Extensions: a security item ah-top-6b claimed <!-- 4b: neutralized; ah-top-6b's record is not on agents or collect-1210-4 -->;
  hosted PostgreSQL has no grants record.
- External-Conversation-Routing:
  - no `platform_namespace` on bindings;
  - `ah manager join` (claimed);
  - no hosted GitHub/GitLab conversation store.
- Existing-VM-Fleet-Setup: the orchestrator does not check SSH host keys.
- Durable-Execution-State-and-HA: load-balancer mTLS
  (`issues/2026-12-07-the-load-balancer-proxies-to-any-backend-over-plain-http.org`).
- Daemon-Hot-Upgrades: the successor payload identity and non-hand-over
  restarts (Live-Upgrades § Defects Found).

**Planned** (milestones own them)

- DBISO-M8/M10: fixtures, the flatten itself.
- Daemon-Hot-Upgrades protocol M1-M5 and DHU-M8..M10.
- Durable FHA-M1..M15 schema and fencing work.
- Enabled-Practices EP4..EP13.
- Department-SaaS-Connectors: GW8 triggers, M4..M16.
- Delegated-Agent-Layer:
  - F.15 locks and leases;
  - presets and manager tools;
  - approval-routing endpoints;
  - outbound-policy PUT and output filters.
- Email-Login-Link-Forwarding: `--mode auto`, the SES adapter, live runs,
  Zoho/iCloud, desktop Tier 2.
- Eye-Tracking: everything but the VUC-E1 prototype.
- Executor-Enrollment M1..M4: per-host sockets and stream tokens, the RBAC
  matrix, the hash-chained policy log, epoch fencing.
- Execution-Profiles: `standing-approvals`. When it lands,
  `admission.rs` `TRUSTED_ONLY_FIELDS` must gain it.
- Executive-Turn-Summary: ETS-AREQ4..8 and 10..18 (no milestone file
  references ETS).
- Extensions EX18..EX20; `[[input_commands]]` (FES-M15).
- External-Conversation-Routing: CKR router FM26.

## Not filed, with reasons

- **Encrypted-Chat-History-Database: SDS-AREQ14 vs the SDS3 first-open
  migration.** The first open copies history from `daemon.sqlite` into a
  new `history.sqlite`. Whether that counts as "converting an existing file"
  or as "creating a new database encrypted", which AREQ14 allows, is a
  reading of the spec, not a clear defect.
- **Encrypted-Chat-History-Database §7.1, "multi-tenant servers answer
  501".** This is the same stale statement ah-top-4a filed for
  Fleet-Session-Archive (claim 232). Fix both texts together.
- **Daemon-Hot-Upgrade-Integration-Test-Design evidence names.**
  `events-before.ahr`, `rest-sse.jsonl` and `acp.jsonl` are replaced by
  decoded projections, which the spec allows.
- **Out of scope, seen in passing.** `specs/WebUI-PRD.md:3366` names
  `POST /api/v1/manager/rooms/invite`, which does not exist.

## Could not check

- Anything that needs a run: WAL/SHM plaintext, live OAuth and mail providers, real VMs, SSH,
  Mutagen, macOS exec and launchd, and rendered WebUI behaviour.
- **Department-SaaS-Connectors:** packaging of `ah-mcp-connector` (Nix,
  nfpm, Homebrew, Electron). The M7d/M7f launch paths were spot-checked
  only.
- **Delegated-Agent-Layer:**
  - convergence of the notification-respond path on the draft state
    machine;
  - escalation on approval timeout;
  - the KbExport, SyntheticDoc and RepoClone resolvers.
- **Encrypted-Chat-History-Database:**
  - PostgreSQL RLS line by line;
  - live provider extraction;
  - whether `daemon.sqlite` and its directory are created owner-only.
    Neither the spec nor the code sets a mode.
- **Executor-Enrollment §5-§6.9:** CONNECT/WebSocket ingress auth, the RPC
  catalogue, presence, capability advertisement and hosted workspace
  operations. All unaudited, because the time went to security.
- **Execution-Profiles:** binding budgets, the dispatch-time grant re-check,
  caller adapters and preview purity.
- **Extensions.md:**
  - the Active Proxy nested schema (:362-512);
  - site-pack SP2-SP4 detail (:1511-1875);
  - the signature v1/v2 framing and revocation readers (:1910-2024).
- **External-Conversation-Routing:**
  - GitHub App fan-out;
  - hosted SECURITY DEFINER resolvers;
  - the per-network matrices (:1109-1543).
- **Email-Login-Link-Forwarding:**
  - the Tier-2 harness rules, redaction and prompt-injection defences;
  - the Apple Mail section;
  - whether an agent-session token in single-user mode can reach
    `/api/v1/login-mailboxes`. This needs a route-allowlist review. <!-- 4b: mechanism removed -->
- **Database-Promotion-Gates:** the platform crates (`ah-billing`,
  `ah-breakage-ingest`), and whether `migration-promotion-gate` is a
  required check.
- **Extensions-Marketplace-WebUI:** the commercial `MarketplacePage`
  (platform submodule).
