# Archived milestone status records

<!-- cspell:ignore TUIR -->

The [remaining 12 records](remaining.md) outside `milestones/` have a separate
inventory with current evidence and the disposition of each group.

This index covers the 46 tracked Markdown status files under `milestones/`
at `661170c62b` (37,585 lines). The archived records retain their original
headings and line order. Their dated results describe the original scope.
The linked Org plans are the places to update open work.

## ACP-Unification

Original path `milestones/ACP-Unification.status.md`. [Archived record](ACP-Unification.md). [Org successor](../../../milestones/ACP-Gaps.plan.org).

The source records M18–M23 complete. ACP Gaps retains the separate optional access-point migration; the unification report is evidence for its shared components.

## ACP.client

Original path `milestones/ACP.client.status.md`. [Archived record](ACP.client.md). [Org successor](../../../milestones/ACP-Gaps.plan.org).

LEGACY-M2 carries forward the outstanding scope. The corrected loadSession checks, stdio resilience, terminal/permission behavior, recorder UI parity and agent interoperability remain open. The related ACP Test Matrix and ACP Sandbox Integration Gaps plans own overlapping work.

## ACP.server

Original path `milestones/ACP.server.status.md`. [Archived record](ACP.server.md). [Org successor](../../../milestones/ACP-Server.milestones.org).

LEGACY-M3 carries forward the outstanding scope. Remaining ACP gateway work includes SDK dispatch, follower evidence, supported transport and daemon acceptance, project/tenant load parity and ACP extension coverage. The legacy M5 notes retire server-side stdio. REST task endpoints and FS snapshots remain with Complete REST API.

## Agent-Anti-Halting

Original path `milestones/Agent-Anti-Halting.status.md`. [Archived record](Agent-Anti-Halting.md). [Org successor](../../../milestones/2026-10-23-Halt-Discovery.milestones.org).

LEGACY-M4 carries forward the outstanding scope. Retain unanswered platform blocked-on-what diagnostics and cross-platform/third-party-agent acceptance from the legacy platform milestones and verification checklist. H3–H7 govern overlapping silent-session classification, macOS investigation and auto-resume, while the Agent Session Supervision plan governs shared supervision.

## Agent-Harbor-GUI

Original path `milestones/Agent-Harbor-GUI.status.md`. [Archived record](Agent-Harbor-GUI.md). [Org successor](../../../milestones/Agent-Harbor-GUI.plan.org).

LEGACY-M5 carries forward the outstanding scope. The existing GUI plan M1–M11 owns the overlapping process, tray, IPC, shortcut, URI and focus capabilities. Retain open GUI release and cross-platform acceptance from the legacy phases, including installation, accessibility and diagnostics where still consistent with the desktop plans.

## AgentHarborFS/AgentHarborFS.review

Original path `milestones/AgentHarborFS/AgentHarborFS.review.status.md`. [Archived record](AgentHarborFS/AgentHarborFS.review.md). [Org successor](../../../milestones/AgentHarborFS/FSKit-Transport-Integration.plan.org).

LEGACY-M6 carries forward the outstanding scope. Preserve unresolved FSKit review follow-ups and coverage for caller identity, byte-level names, per-open handles, cache reads, xattrs and rename/replace. Keep the legacy findings and verified fixes as evidence; the FSKit transport plan governs ongoing integration.

## AgentHarborFS/AgentHarborFS

Original path `milestones/AgentHarborFS/AgentHarborFS.status.md`. [Archived record](AgentHarborFS/AgentHarborFS.md). [Org successor](../../../milestones/AgentHarborFS/Adapter-Thinning.milestones.org).

LEGACY-M7 carries forward the outstanding scope. Preserve unresolved M10–M12 control-plane, platform integration, security and acceptance gaps, outstanding FSKit packaging/approval and coverage from M13–M22, and the unverified backstore/interpose follow-ups. FSKit Transport Integration and Windows Interpose Parity own the overlap on their respective platforms.

## AgentHarborFS/FUSE

Original path `milestones/AgentHarborFS/FUSE.status.md`. [Archived record](AgentHarborFS/FUSE.md). [Org successor](../../../milestones/AgentHarborFS/Shared-Test-Suite-pjdfstest-Parity.plan.org).

LEGACY-M8 carries forward the outstanding scope. The November 2025 harness rerun is historical evidence for F1–F5 and F7–F10. Retain F6 performance, unresolved FUSE packaging, mount/control-plane and integration acceptance, and the residual F8 copy-file-range item. The shared suite owns overlapping conformance testing.

## Auto-Daemonization

Original path `milestones/Auto-Daemonization.status.md`. [Archived record](Auto-Daemonization.md). [Org successor](../../../milestones/2026-11-18-Slint-Tray-and-Launcher.milestones.org).

LEGACY-M9 carries forward the outstanding scope. Retain M12b/c/g/h GUI and latency checks and the open M13/M14 producer and integration checks. STL-M18 owns the M12j sole tray and shortcut owner; STL-M16/M17 and M20/M21 govern residency/live and Windows acceptance. Preserve the open audit corrections to M12 rather than updating historical results.

## Cloud-Automation

Original path `milestones/Cloud-Automation.status.md`. [Archived record](Cloud-Automation.md). [Org successor](../../../milestones/2026-11-19-Cloud-Sessions.milestones.org).

LEGACY-M10 carries forward the outstanding scope. The record's current-status banner reports M0/M1, chat adapters and Maildir shipped despite older pending headings. Retain unverified live adapter coverage, synchronization/monitoring and advanced provider behavior. CLD-M13/M14 govern the ACP integration that supersedes per-provider submission and polling for the providers in CLD-AREQ20.

## Cloud-Providers/Claude-Code-Web

Original path `milestones/Cloud-Providers/Claude-Code-Web.status.md`. [Archived record](Cloud-Providers/Claude-Code-Web.md). [Org successor](../../../milestones/2026-11-19-Cloud-Sessions.milestones.org).

CLD-M1/M6/M9 take over login/GitHub setup, CLD-M2–M5 the session lifecycle, CLD-M13 the ACP session surface and CLD-M15 browser launch. Those milestones replace CC.0–CC.4’s separate Playwright workflow for this provider. The session plan retains its live validation states.

## Cloud-Providers/Codex

Original path `milestones/Cloud-Providers/Codex.status.md`. [Archived record](Cloud-Providers/Codex.md). [Org successor](../../../milestones/2026-11-19-Cloud-Sessions.milestones.org).

[CODEX-M1](../../../milestones/2026-12-14-Codex-Cloud-Environments.milestones.org) owns environment creation and modification. The migration keeps the manager-authored ID and verification states.

[LEGACY-M12: Codex provider workflows legacy follow-ups](../../../milestones/2026-11-19-Cloud-Sessions.milestones.org) carries forward provider-specific gaps under CLD-AREQ20. The [CLI mismatch issue](../../../issues/2026-12-10-jules-cloud-and-codex-web-specs-name-agent-spellings-and-commands-the-cli-does-not-have.org) gives the release and command evidence.

- **C.0**. GitHub connection setup remains unresolved. Retain the connection check, repository access selection and human authorization handoff.
- **C.1**. Environment creation is covered by CODEX-M1. Selection and readiness of an existing environment still need verification beyond the CODEX-M1 create/edit cases.
- **C.2**. The old cloud CLI and button-to-task-id interface are superseded by CLD-AREQ20 and the release gate. Retain Codex-specific submission and provider error handling behind the ACP session surface.
- **C.3**. The separate follow-cloud-task path is superseded by CLD-AREQ20. Codex-specific event streaming and error/completion detection remain open; CLD-M14 does not claim delivery for every provider.
- **C.4**. Diff and changed-file extraction, PR creation and resulting URL remain unresolved. Outward changes follow the existing approval policy in APR-AREQ1.
- **C.5**. The embedded login path is superseded by the interactive login request and verified carry flow. Codex-specific login detection, expiry and MFA handoff remain unverified.
- **Mock page**. Coverage remains open for Codex environment selection, task submission, streamed logs, result review and auth expiry. Historical mock commands are evidence of the original proposed verification.

## Cloud-Providers/Copilot

Original path `milestones/Cloud-Providers/Copilot.status.md`. [Archived record](Cloud-Providers/Copilot.md). [Org successor](../../../milestones/2026-11-19-Cloud-Sessions.milestones.org).

LEGACY-M13 carries forward the outstanding scope. Retain CP.0–CP.6 provider setup, issue assignment, PR detection, progress/feedback, result extraction and authentication as unresolved provider work. CLD-M13/M14 do not establish that Copilot's specific flows were delivered.

## Cloud-Providers/Cursor

Original path `milestones/Cloud-Providers/Cursor.status.md`. [Archived record](Cloud-Providers/Cursor.md). [Org successor](../../../milestones/2026-11-19-Cloud-Sessions.milestones.org).

LEGACY-M14 carries forward the outstanding scope. Retain CU.0–CU.4 provider setup, task submission, progress, result extraction and login gaps. The local Cursor launcher is a different integration.

## Cloud-Providers/Jules

Original path `milestones/Cloud-Providers/Jules.status.md`. [Archived record](Cloud-Providers/Jules.md). [Org successor](../../../milestones/2026-11-19-Cloud-Sessions.milestones.org).

LEGACY-M15 carries forward the outstanding scope. Retain J.0–J.6 setup, repository selection, submission, review and approval, progress, results and login gaps, with the existing open Jules CLI mismatch issue governing the deprecated command interface.

## Cloud-VM-Adapters

Original path `milestones/Cloud-VM-Adapters.status.md`. [Archived record](Cloud-VM-Adapters.md). [Org successor](../../../milestones/Cloud-VM-Adapter-Protocol.milestones.org).

The source records CV1–CV15 and SC13–SC15 research, implementation and mock/cluster acceptance complete. Optional per-account live checks stay with the Linux build-host work in its section 6; the Org plan governs protocol follow-ups.

## Configuration

Original path `milestones/Configuration.status.md`. [Archived record](Configuration.md). [Org successor](../../../milestones/2026-09-25-Configuration-System.milestones.org).

LEGACY-M17 carries forward the outstanding scope. Retain legacy integration and verification gaps for startup, UI, repository, browser, filesystem, network, execution and logging configuration. Code-first schemas, validation and conformance use the Org plan M1–M6; layer redesign is owned by Configuration System Reform CFG1–CFG7.

## Credentials-Management

Original path `milestones/Credentials-Management.status.md`. [Archived record](Credentials-Management.md). [Org successor](../../../milestones/Credential-Automation.milestones.org).

LEGACY-M18 carries forward the outstanding scope. M1 has four unchecked registry checks. The archived source marks M2–M6, M8 and M9 complete and retains their verification results.

## Dev-VM-Sessions

Original path `milestones/Dev-VM-Sessions.status.md`. [Archived record](Dev-VM-Sessions.md). [Org successor](../../../milestones/Legacy-Retirement-Integration.plan.org).

LEGACY-M19 carries forward the outstanding scope. M1–M7 are recorded complete. Preserve the M6 live smoke checks still unchecked in the source; LR1–LR4 govern the related first-class activation, VM provisioning and tunnel retirement work.

## Docs-Site

Original path `milestones/Docs-Site.status.md`. [Archived record](Docs-Site.md). [Org successor](../../../milestones/2026-10-01-Overhaul-Public-Content.milestones.org).

LEGACY-M20 carries forward the outstanding scope. Retain unfinished navigation, authoring, content, branding, version surfacing and build/search verification from the Docs Site plan. Localization L10N.T8 owns the separately tracked i18n item and its dependency.

## First.Release

Original path `milestones/First.Release.status.md`. [Archived record](First.Release.md). [Org successor](../../../milestones/Release-Workflow-Improvements.plan.org).

LEGACY-M21 carries forward the uncovered R5 remote manual acceptance, R8 normalized output across live/replay/REST, R18 recorder approval and replay,
R24 schema conformance, R25 enum parity, and remaining hosted setup, production package and documentation acceptance. R5's headline is checked and both
manual recipes exist. Its detailed smoke and REST-client checks lack recorded results. The R24 clean-slate reset assumption is superseded by the
[database migration freeze and registered flatten rules](../../../specs/Database-Promotion-Gates.md#the-freeze-set).

- R1–R4, R6, R9 and R14 point to the MUX, R2–R4, FUSE, R9 and Docs Site rows below. R15's scoped verification is checked in its own report, which has its own row below.
- R7, R16, R17 and R22 concern README acceptance, production package checks, release publishing, and hosted setup. Current [release gates](../../../milestones/2026-11-23-Version-0.7.0-Release.milestones.org) cover the release lanes named there, with remaining acceptance in LEGACY-M21.
- R11–R12, R13, and R19–R21 are tracked through the [activity view](../../../milestones/Activity-View-Fidelity.milestones.org), [filesystem provider branch trial](../../../milestones/2026-11-06-AgentHarborFS-Branch-Trial.milestones.org), and [testing reforms](../../../milestones/Testing-Reforms.plan.org) and [agent test matrix](../../../milestones/Agent-Test-Matrix-Completion.milestones.org) plans. Their historical proof scope stays with the archived R11–R13 and R19–R21 checklists.
- R23 uses the [Complete REST API plan](../../../milestones/Complete-REST-API.milestones.org). The archive records R10, R26 and R27 checked.

## Handling-AH-URL-Scheme

Original path `milestones/Handling-AH-URL-Scheme.status.md`. [Archived record](Handling-AH-URL-Scheme.md). [Org successor](../../../milestones/Agent-Harbor-GUI.plan.org).

LEGACY-M22 carries forward the outstanding scope. GUI M4/M10/M11 and Complete REST API M13 own overlapping registration, portal/deep-link focus and Open IDE work; retain open launch/reuse, create confirmation and cross-platform protocol acceptance where not covered there.

## LLM-API-Proxy-MITM

Original path `milestones/LLM-API-Proxy-MITM.status.md`. [Archived record](LLM-API-Proxy-MITM.md). [Org successor](../../../milestones/LLM-API-Proxy-MITM.milestones.org).

LEGACY-M23 carries forward the outstanding scope. Existing M0 and M1 own unsupported protocols and export-safe plaintext semantics. Retain pending upstream HTTP/2, streamed request bodies, provider parsing, dynamic SNI/routing, runtime probes and session association from the provider-grade follow-up section.

## Local-Sandboxing-on-macOS

Original path `milestones/Local-Sandboxing-on-macOS.status.md`. [Archived record](Local-Sandboxing-on-macOS.md). [Org successor](../../../milestones/Sandbox-Profiles.milestones.org).

LEGACY-M24 carries forward the outstanding scope. Retain legacy M2/M8 cross-platform mount and acceptance gaps and the M4–M7/M9–M11 deferred platform/security checks subject to current sandbox and signing design. FSKit integration owns corresponding transport work; preserve Endpoint Security as a legacy approach pending comparison with governing specs.

## MVP

Original path `milestones/MVP.status.md`. [Archived record](MVP.md). [Org successor](../../../milestones/CLI-Feature-Implementation.milestones.org).

LEGACY-M25 carries forward the outstanding scope. Retain unresolved CLI task/time-travel/sandbox acceptance and full-PRD items where still applicable. Existing TUI, WebUI and release plans own their respective UI and release follow-ups; legacy MVP completion checkboxes stay as historical evidence.

## Multi-OS-Testing

Original path `milestones/Multi-OS-Testing.status.md`. [Archived record](Multi-OS-Testing.md). [Org successor](../../../milestones/Fleet-Connect.milestones.org).

LEGACY-M26 carries forward the outstanding scope. Retain M4.6 real VM execution, M5 cross-platform VM simulation and M9 observability/REST verification. Existing VM fleet, executor enrollment and the CLI fleet plans retain their newer state.

## Multi-Repository-Support

Original path `milestones/Multi-Repository-Support.status.md`. [Archived record](Multi-Repository-Support.md). [Org successor](../../../milestones/Multi-Repository-Support.milestones.org).

LEGACY-M27 carries forward the outstanding scope. Retain the unfinished local registry, remote provider/OAuth, repository and branch UI integration, and migration/scale/test acceptance in phases 4–8. Repository-state fetching and account routing plans already own their narrower features; preserve user-facing repo selection, branch and provider work separately.

## Nix-Devcontainer/Devcontainer-Design

Original path `milestones/Nix-Devcontainer/Devcontainer-Design.status.md`. [Archived record](Nix-Devcontainer/Devcontainer-Design.md). [Org successor](../../../milestones/AH-Server-Consolidation.plan.org).

LEGACY-M28 carries forward the outstanding scope. M0–M5 shipped under SC11 per the source. SC28 replaces the hybrid base assumption with two image families and SC10 governs the unified run path. M6 recorder receipt and M7–M9 cross-platform, publication and docs verification remain unresolved.

## R15

Original path `milestones/R15.status.md`. [Archived record](R15.md). [Org successor](../../../milestones/CLI-Feature-Implementation.milestones.org).

R15 records every M1–M5 verification item as checked. The CLI plan tracks current command work. The separate [REST delivery issue](../../../issues/2026-10-01-rest-task-delivery-is-stored-but-never-applied.org) concerns a different execution path.

## R2

Original path `milestones/R2.status.md`. [Archived record](R2.md). [Org successor](../../../milestones/2026-12-09-TUI-Round4-Design.milestones.org).

LEGACY-M30 carries forward the outstanding scope. Preserve R2 M2–M5 asynchronous model selection, recovery and release-scenario gaps. Keep covered multi-agent UI behaviors in the existing TUI model/menu and scenario milestones.

## R3

Original path `milestones/R3.status.md`. [Archived record](R3.md). [Org successor](../../../milestones/2026-12-09-TUI-Round4-Design.milestones.org).

LEGACY-M31 carries forward the outstanding scope. TUIR-M5 owns the current composer. Carry forward R3 navigation/scrolling, autocomplete, autosave, footer and mouse acceptance that remains unresolved under the current TUI.

## R4

Original path `milestones/R4.status.md`. [Archived record](R4.md). [Org successor](../../../milestones/2026-11-06-AgentHarborFS-Branch-Trial.milestones.org).

LEGACY-M32 carries forward the outstanding scope. Retain R4 M3–M5's platform-specific task execution, UI health and cross-platform regression proof that remains uncovered. M1/M2 historical states and the current transport milestone states remain authoritative.

## R9

Original path `milestones/R9.status.md`. [Archived record](R9.md). [Org successor](../../../milestones/Command-Output-Capture.milestones.org).

LEGACY-M33 carries forward the outstanding scope. Retain unresolved command-output M3–M9 coverage (cross-platform tracing, AHR ingestion/correlation, persistence, API/UI and reliability), especially macOS variadic fcntl compatibility. LLM request capture and AHR event fusion own their overlapping evidence.

## REST-Service/REST-Service

Original path `milestones/REST-Service/REST-Service.status.md`. [Archived record](REST-Service/REST-Service.md). [Org successor](../../../milestones/Complete-REST-API.milestones.org).

LEGACY-M34 carries forward the outstanding scope. Use existing milestones for task lifecycle, snapshots, branches, time travel, feedback and REST scenario work. Retain legacy REST integration and coverage gaps outside those milestones; current API contracts govern any obsolete endpoint prose.

## Sandboxing/Local-Sandboxing-on-Linux

Original path `milestones/Sandboxing/Local-Sandboxing-on-Linux.status.md`. [Archived record](Sandboxing/Local-Sandboxing-on-Linux.md). [Org successor](../../../milestones/2026-09-29-Bwrap-Retirement.milestones.org).

LEGACY-M35 carries forward the outstanding scope. The Bwrap Retirement plan M4/M5 owns retirement of the old bwrap/crate path. Preserve outstanding privileged debugging E2E and the M22 PAM follow-up, along with relevant network/CLI acceptance under the supported Linux sandbox.

## Sandboxing/Local-Sandboxing-on-Windows

Original path `milestones/Sandboxing/Local-Sandboxing-on-Windows.status.md`. [Archived record](Sandboxing/Local-Sandboxing-on-Windows.md). [Org successor](../../../milestones/Sandboxing/Windows-Sandbox-Path-Class-Enforcement.milestones.org).

LEGACY-M36 carries forward the outstanding scope. Carry forward pending Windows sandbox review and acceptance around both interpose and opt-in AppContainer, including filesystem policy, process/network restriction and configuration/test gaps. Preserve the distinction from WinFsp filesystem transport and respect Windows Sandbox Transparency's current scope.

## Scenario-Format

Original path `milestones/Scenario-Format.status.md`. [Archived record](Scenario-Format.md). [Org successor](../../../milestones/Scenario-Event-Testing.plan.org).

LEGACY-M37 carries forward the outstanding scope. Keep completed structured format, rules and permission work in the record. Retain outstanding LoadSession, ACP capabilities/timeline, rich content, runner/mock integration, agentQuestion, and schema/docs tests that still apply. The source explicitly retires the legacy timeline shapes.

## TUI-Dashboard-MVP

Original path `milestones/TUI-Dashboard-MVP.status.md`. [Archived record](TUI-Dashboard-MVP.md). [Org successor](../../../milestones/2026-12-09-TUI-Round4-Design.milestones.org).

LEGACY-M38 carries forward the outstanding scope. The round-4 plan governs current dashboard interaction; preserve unverified partially implemented/untested QA cases, especially live scenario fixtures, in the TUI dashboard work alongside the existing live scenario loop plan.

## TUI

Original path `milestones/TUI.status.md`. [Archived record](TUI.md). [Org successor](../../../milestones/2026-12-09-TUI-Round4-Design.milestones.org).

LEGACY-M39 carries forward the outstanding scope. Retain settings, task-dashboard and hard-gated packaging/documentation acceptance not accounted for by TUIR or STL. Existing TUIR interaction milestones own their updated designs; the January test report stays historical.

## Terminal-Multiplexers/MUX

Original path `milestones/Terminal-Multiplexers/MUX.status.md`. [Archived record](Terminal-Multiplexers/MUX.md). [Org successor](../../../milestones/Multiplexer-Integration.milestones.org).

LEGACY-M40 carries forward the outstanding scope. Retain R1 and per-backend M1–M12 integration, detection, terminal behavior and validation gaps across supported backends. Historical checked items and evidence remain in the archive; current backend support governs whether optional milestone probes still apply.

## VM-Recipes-for-Multi-OS-Testing

Original path `milestones/VM-Recipes-for-Multi-OS-Testing.status.md`. [Archived record](VM-Recipes-for-Multi-OS-Testing.md). [Org successor](../../../milestones/macOS-SIP-Off-VM-Automation.milestones.org).

LEGACY-M41 carries forward the outstanding scope. Source's May 31 update explicitly supersedes M17–M22 OCR provisioning for macOS-on-macOS with Tart. Preserve open cross-host, multi-version and CI acceptance for the lanes where the record says the older path still applies, plus unresolved checks outside the Tart replacement.

## Voice-Local-Backends

Original path `milestones/Voice-Local-Backends.status.md`. [Archived record](Voice-Local-Backends.md). [Org successor](../../../milestones/2026-11-21-Voice-Use-Cases.milestones.org).

The record labels L1–L10 complete and preserves the backend and synthetic call results. [Voice Calls In Product](../../../milestones/2026-11-27-Voice-Calls-In-Product.milestones.org)
LEGACY-M42A retains live WebRTC input/output, true barge-in and upstream manager interrupt, Slack/Telegram adapter acceptance, and the remaining real capture disclosure and shared artifact retention/deletion.
The Voice Use Cases plan's LEGACY-M42B retains the consented human WAV corpus expansion alongside VUC-T1's frozen synthetic baseline and VUC-T7a's real-use data collection.

## WebUI-MVVM-Enhancements

Original path `milestones/WebUI-MVVM-Enhancements.status.md`. [Archived record](WebUI-MVVM-Enhancements.md). [Org successor](../../../milestones/WebUI-E2E-Testing.plan.org).

LEGACY-M43 carries forward the outstanding scope. Retain the M-ENH-1–12 pending task options, timeline, card/search, task/session and feedback ViewModel work only where current WebUI architecture and coverage do not supersede it. The existing E2E plan and WebUI Brief Gaps have authoritative states for covered behavior.

## WebUI-MVVM-Gaps

Original path `milestones/WebUI-MVVM-Gaps.status.md`. [Archived record](WebUI-MVVM-Gaps.md). [Org successor](../../../milestones/WebUI-E2E-Testing.plan.org).

The source explicitly records M-MVVM-1–10 complete. Retain its dated results and older verification checklists as evidence; the WebUI E2E plan governs later coverage.

## WebUI

Original path `milestones/WebUI.status.md`. [Archived record](WebUI.md). [Org successor](../../../milestones/WebUI-E2E-Testing.plan.org).

LEGACY-M45 carries forward the outstanding scope. The E2E plan owns autosave, SSE, component scenarios, accessibility and performance testing. Preserve unaccounted-for API contract, authoring/tooling and integration acceptance from Current Outstanding Tasks, while keeping dated skipped-test counts as evidence.

## Windows.Release

Original path `milestones/Windows.Release.status.md`. [Archived record](Windows.Release.md). [Org successor](../../../milestones/2026-11-23-Version-0.7.0-Release.milestones.org).

LEGACY-M46 carries forward the outstanding scope. Release REL-M1–M3 and M6 govern current Windows dependencies, builds and dry run; keep unresolved W4 cross-platform installation/runtime end-to-end validation where REL-M6 and Windows Test Parity do not cover it. Retain W1–W3 history.
