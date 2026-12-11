# Threat-model audit: Agent Harbor computer use, agents driving the operator's desktop and VM desktops (tm-ah-computer-use, 2026-12-10)

<!-- cspell:ignore wayvnc rustdesk Seatbelt neutralised -->

Session `tm-ah-computer-use`.

- **Method.** A code-reading audit: no builds, tests, services or network probes.
- **Revision audited.** `agents` **438d06f7ab** (2026-12-11 01:10 +0200). The brief named
  455b516656.
- **Re-check before filing.** The cited files were checked again at `origin/agents`
  **b7b7b366bb**. None of the cited code changed.
- **Duplicates.** Searched with `issues/` at that tip and with `audit-claim check`.
- **Second reader.** Every filed finding was re-read and agreed by an independent sub-agent,
  covering the defect, its reachability from a listed actor, and the severity.

## Surfaces read

| Surface                           | Paths at 438d06f7ab                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| MCP server and tools              | `crates/ah-cli/src/use_cmd/desktop/{mcp_server.rs, mcp_exec.rs, mcp_tools.rs}`                                                                                                                                                                                                                                                                                                                                                                                                       |
| Daemon-mediated input (DMI)       | `crates/ah-server/src/{desktop_input.rs, launchd_start.rs}`, `crates/ah-server/src/rpc/server.rs` (peer attestation, dispatch), `crates/ah-core/src/desktop_input.rs`, `crates/ah-cli/src/use_cmd/desktop/daemon_input.rs`, `crates/ah-cli/src/daemon/desktop_input.rs` (git show)                                                                                                                                                                                                   |
| Sessions, substrates, isolation   | `crates/ah-cli/src/use_cmd/desktop/{session.rs, session_supervisor.rs, lifecycle.rs, substrate.rs, substrate_session.rs, substrate_runner.rs, linux_substrate.rs, macos_substrate.rs, macos_isolated.rs, provider.rs, convenience.rs, actions.rs, pointer.rs, linux_pointer.rs, focus_window.rs, appium_manager.rs, macos_appium.rs, webdriver.rs, tree.rs, elements.rs}`, `crates/ah-cli/src/display_session.rs` (git show), `crates/ah-private-desktop`, `crates/ah-desktop-focus` |
| Agent launch wiring               | `crates/ah-cli/src/agent/start.rs` (`--with-desktop`, git show), `crates/ah-agents/src/mcp_config.rs` (git show)                                                                                                                                                                                                                                                                                                                                                                     |
| Remote view                       | `crates/ah-cli/src/use_cmd/desktop/{remote_view_registry.rs, session_remote_view.rs, rustdesk_provider.rs, rustdesk_host_claim.rs, wayvnc_provider.rs}`, `crates/ah-domain-types/src/remote_view.rs`                                                                                                                                                                                                                                                                                 |
| Login sessions and surfaces       | `crates/ah-cli/src/use_cmd/desktop/{login_session_cmd.rs, login_surface_registry.rs, browser_profile.rs}`, `crates/ah-domain-types/src/login_surface.rs`, `crates/ah-rest-server/src/handlers/{login.rs, login/surface_process.rs, novnc_proxy.rs, remote_view.rs}`, `crates/ah-rest-server/src/handoff_view_proxy.rs`, `webui/shared/src/components/remote-view/RemoteViewPanel.tsx` (git show)                                                                                     |
| Capture, OCR, speech              | `crates/ah-cli/src/use_cmd/desktop/{capture.rs, capture_blocks.rs, capture_native_macos.rs, capture_native_windows.rs, macos_capture.rs, ocr.rs, script_runner.rs, speech.rs, macos_announcements.rs}`, `fixtures/computer-use/speech-provider/*`, `fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py` (git show)                                                                                                                                                           |
| Screen activity and archive       | `crates/ah-screen-activity` (exclusions, staging, snapshot, accessibility), `crates/ah-screen-archive`, `crates/ah-rest-server/src/handlers/approval_surfaces.rs`, `crates/ah-rest-server/src/approval_surface_hosts.rs`                                                                                                                                                                                                                                                             |
| VM computer use                   | `crates/ah-vm-computer-use` (rfb, input, screen, ocr, client)                                                                                                                                                                                                                                                                                                                                                                                                                        |
| Sandbox context, for reachability | `crates/ah-sandbox-macos/src/lib.rs` and `crates/ah-config-types/src/sandbox.rs` (git show); `nix/vm-recipes/macos-executor/provision-macos-executor-image.sh` (git show)                                                                                                                                                                                                                                                                                                            |

## Model sections checked

- `specs/Computer-Use/Computer-Use.md`:
  - § MCP Tools, § Agent and Task Integration (session exclusivity);
  - § Execution Modes and § Selecting the execution mode (`local` opt-in, no silent fallback);
  - § Daemon-mediated desktop input (DMI-AREQ1): Authorization items 1-5, the kill switch, the
    visible indicator, secure-field exclusion;
  - § Isolated Agent Desktop Sessions, § Session Recording, § Remote Desktop Access
    (RustDesk baseline, VNC/noVNC fallback, human-attention hand-off).
- `specs/Computer-Use/VM-Powered-Computer-Use.md`, `specs/Computer-Use/GuiAssert-Substrate.md`
  (sessions, the state directory), `specs/Computer-Use/Skills/Desktop-Automation.md`.
- `specs/Interactive-Login-Requests.md` § Per-request authorization (lines 296-308).
- `specs/CLI/desktop.md`: login-session surfaces, daemon-mediated execution.
- `docs/Security-Review-Threat-Model.md`: trust boundaries and threat actors. It has no
  computer-use section.
- `specs/Credential-Threat-Model.md`: T4c (screen capture) and invariant 11 (display is
  disclosure; the screen activity archive excludes Agent Harbor windows).

## Findings filed

Five, all `security: true`, all reported to audit-mgr before filing.

| #   | Issue                                      |
| --- | ------------------------------------------ |
| 1   | a security record held until its fix lands |
| 2   | a security record held until its fix lands |
| 3   | a security record held until its fix lands |
| 4   | a security record held until its fix lands |
| 5   | a security record held until its fix lands |

**Impact and priority mapping**: HELD, fix pending. <!-- 4b: neutralised -->

No finding showed an agent escaping a correctly selected nested desktop into the operator's
session (see "Checked and sound").

## Deferred (ranked; not filed)

1. **Desktop input authorization**: HELD, fix pending. <!-- 4b: neutralised -->
2. **macOS isolated dispatch**: HELD, fix pending. <!-- 4b: neutralised -->
3. **MCP remote-view tools**: HELD, fix pending. <!-- 4b: neutralised -->
4. **Desktop capability scope**: HELD, fix pending. <!-- 4b: neutralised -->
5. **Desktop stop controls**: HELD, fix pending. <!-- 4b: neutralised -->
6. **Remote-view registry**: HELD, fix pending. <!-- 4b: neutralised -->
7. **Speech-capture fixtures**: HELD, fix pending. <!-- 4b: neutralised -->
8. **Native substrate**: HELD, fix pending. <!-- 4b: neutralised -->
9. **macOS desktop daemon**: HELD, fix pending. <!-- 4b: neutralised -->
10. **Recording control**: HELD, fix pending. <!-- 4b: neutralised -->
11. **Session identifiers**: HELD, fix pending. <!-- 4b: neutralised -->
12. **Remote-view relay**: HELD, fix pending. <!-- 4b: neutralised -->
13. **VM RFB client**: HELD, fix pending. <!-- 4b: neutralised -->

## Checked and sound

- **DMI capability tokens.** 256-bit `OsRng`, stored as SHA-256 digests and redacted in
  `Debug`. Bound to the session (a token for session A is refused for B), with an expiry and a
  verb class, and re-checked under lock after the consent question.
- **Attestation and audit.**
  - Sandboxed callers cannot pass as the user: classification uses kernel facts (macOS
    `sandbox_check` plus the code signature from the audit token; Linux PID namespace plus
    pidfd).
  - Production consent is `DenyConsent`.
  - The audit log records typed text as its length only.
  - The rate limit is 20/s with a burst of 50.
  - Only the user can `stop-all` or `resume`.
- **MCP server.**
  - Stdio only.
  - Tier 1-3 tools are pinned to the server's `--session`; a per-call `session` is ignored
    (`mcp_server.rs:155-157`).
  - `desktop_run_script` and `desktop_launch` never execute: they are describe-only on the
    native substrate and refused on GuiAssert.
- **Isolation.**
  - `LinuxSubstrate::bootstrap` fails rather than falling back to the operator's display
    (`linux_substrate.rs:60-97`).
  - `local` is explicit on Linux.
  - The private D-Bus lives in a `0700` runtime directory.
- **Approval surfaces.**
  - Owner-only Unix sockets in a private directory, which the proxy pins and re-checks.
  - A person credential is required.
  - The host process is non-dumpable.
- **Hand-off view proxy.** Host, Origin, the person credential, and a CSP `sandbox` on the
  proxied page.
- **RustDesk host configuration**: HELD, fix pending. <!-- 4b: neutralised -->
- **macOS isolated gate.** The signature is evaluated; `bundle.executable` traversal is
  refused; plist arguments are XML-escaped.
- **Screen archive.** Not wired into production (`NoScreenArchives`). Sealed chunks, and an
  owner-only lock file.
- **`ah desktop snapshot`.** Exclusions are applied in memory before staging, and staging is
  `0700`/`0600`.

## Not checked

- **Upstream remote-view and automation behaviour**: HELD, fix pending. <!-- 4b: neutralised -->
- GuiAssert internals: the `host` session, the contents of `envUnset`, and where its serve
  socket lives.
- Runtime TCC behaviour: the responsible process of a launchd-started daemon (M7), and
  Automation Mode prompts.
- Windows capture paths, which are behind an off-by-default feature.
- **Agent launch under the default sandbox**: HELD, fix pending. <!-- 4b: neutralised -->
- Whether the published macOS executor image (v0.1.0, from be29df22) contains the isolated
  dispatch code read here.
- The routed items listed in the brief were not re-examined. No new evidence for them came up.
  **Routed-item overlap**: HELD, fix pending. <!-- 4b: neutralised -->
