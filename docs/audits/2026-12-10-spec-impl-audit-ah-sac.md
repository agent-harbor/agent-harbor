# Spec-vs-implementation audit: ah-sac (specs/Shared-Agent-Configuration, specs/Computer-Use, specs/Internal), 2026-12-10

<!-- cspell:ignore analyser guiassert keysym libspeechd nixtheplanet speechd ssml wlrctl -->

Session `audit-ah-sac` on the audit host, under the audit manager (continuation of the retired
`audit-ah-sac`, which made no ledger or commits). Audited at
`origin/agents` = `3ea0520f05330c74cc36ccda864aff357c76988d` (cited `@3ea0520f`). Method: code
reading, `rg` over the tip's tree and `git show`/`git grep` of the object store; nothing was built
or run. Each finding was de-duplicated against `issues/`, the spec's own status/open items, the
milestones, and the audit manager's claim ledger (`audit-claim`). All issues are filed `provisional`.

Classifications: IMPLEMENTED, DIFFERS, MISSING, UNSPECIFIED, CONTRADICTS. Only the
non-IMPLEMENTED requirements are listed per spec.

## Totals

21 of 21 specs audited (Shared-Agent-Configuration 10, Computer-Use 6, Internal 5). Requirements
classified: about 416 implemented / 46 differ / 23 missing (most of them marked planned by a
milestone) / 10 unspecified / 29 contradict. 44 provisional issues filed, 10 of them security
findings (reported to the audit manager as found), all registered in `audit-claim` under `ah-sac`.
Sub-agents (max effort) audited SAC part 1 (README, Session-Settings, Agent-Specific),
SAC part 2 (the other seven SAC pages), Computer-Use.md and GuiAssert-Substrate.md; this session
audited specs/Internal and the four smaller Computer-Use specs, and merged and checked the rest.

Rechecked at `origin/agents` = `2c65104bce` before the final commit: the two commits since
`3ea0520f` (SAC-M14 tier resolver; two unrelated issue files) touch no filed finding. SAC-M14
resolves the model-tier items listed below as PLANNED.

Security issues:

- `issues/2026-12-10-the-cursor-cli-and-minimax-code-launchers-drop-the-agent-config-launch-arguments-the-report-calls-delivered.org`
- `issues/2026-12-10-an-agent-sandbox-table-that-leaves-network-unset-does-not-deliver-the-spec-default-off.org`
- `issues/2026-12-10-a-repository-layer-can-switch-off-a-trusted-layers-hook-with-enabled-false-without-consent.org`
- `issues/2026-12-10-what-one-session-delivers-into-an-agents-shared-managed-home-reaches-the-agents-concurrent-sessions.org`
- `issues/2026-12-10-agent-config-teardown-deletes-through-a-directory-the-agent-replaced-with-a-symbolic-link-security.org`
- `issues/2026-12-10-claude-codes-native-pass-through-can-set-the-proxy-and-credential-variables-that-agent-config-env-refuses-security.org`
- `issues/2026-12-10-under-a-third-party-grant-the-invoking-users-own-input-can-loosen-agent-configs-approval-mode-and-dangerous-command-guard-security.org`
- `issues/2026-12-10-a-repository-toggle-restores-a-disabled-prompt-file-shell-command-without-consent-security.org`
- `issues/2026-12-10-desktop-session-metadata-and-guiassert-state-default-to-a-shared-tmp-directory-that-is-used-whoever-created-it-security.org`
- `issues/2026-12-10-a-wayvnc-session-remote-view-attaches-to-the-display-of-the-shell-that-starts-it-not-to-the-sessions-display.org`

What no section could check: nothing was built or run, so every issue is `provisional` and
names its confirming test; no independent second reader checked the sub-agents' records (the
light-mode limit of two sub-agents was spent on auditing); third-party agent behaviour is quoted
from the repository's own measurements; macOS/Windows/live-desktop behaviour and anything in
`metacraft-labs/nixos-modules` or GuiAssert's own repository are out of reach.

## Sections

| Spec                                                       | Lines | Status | impl / differs / missing / unspec / contradicts        | Issues filed                                     |
| ---------------------------------------------------------- | ----- | ------ | ------------------------------------------------------ | ------------------------------------------------ |
| specs/Internal/Threading-Model.md                          | 231   | done   | 4 / 0 / 2 / 0 / 0                                      | 1                                                |
| specs/Internal/IMPLEMENTATION-READINESS-CHECKLIST.md       | 317   | done   | 3 / 2 / 0 / 0 / 0                                      | shared (2)                                       |
| specs/Internal/Multi-OS-VM-Infrastructure-Architecture.md  | 1652  | done   | 6 / 2 / 0 / 0 / 1                                      | shared (2) + 1                                   |
| specs/Internal/ADR-macOS-Installation-Images.md            | 363   | done   | 5 / 2 / 0 / 0 / 1                                      | 1 + shared                                       |
| specs/Internal/macOS-Multi-Version-Support.md              | 657   | done   | 8 / 3 / 0 / 0 / 0                                      | 1 + shared                                       |
| specs/Shared-Agent-Configuration/README.md                 | 844   | done   | 38 / 3 / 1 / 0 / 4 (+3 planned, 4 dup)                 | 5                                                |
| specs/Shared-Agent-Configuration/Session-Settings.md       | 692   | done   | 30 / 1 / 0 / 0 / 2 (+1 planned, 3 dup)                 | 2                                                |
| specs/Shared-Agent-Configuration/Agent-Specific.md         | 525   | done   | 28 / 1 / 0 / 0 / 3 (+1 dup)                            | 2                                                |
| specs/Shared-Agent-Configuration/Permissions.md            | 227   | done   | 21 / 1 / 0 / 1 / 0                                     | 0 (shared-home issue counted under I&R)          |
| specs/Shared-Agent-Configuration/Agent-Sandbox.md          | 121   | done   | 10 / 3 / 0 / 1 / 2                                     | 3                                                |
| specs/Shared-Agent-Configuration/Hooks.md                  | 335   | done   | 21 / 0 / 0 / 1 / 0                                     | 1                                                |
| specs/Shared-Agent-Configuration/Commands.md               | 227   | done   | 16 / 0 / 0 / 0 / 1                                     | 0                                                |
| specs/Shared-Agent-Configuration/Subagents.md              | 150   | done   | 7 / 0 / 0 / 0 / 0                                      | 0                                                |
| specs/Shared-Agent-Configuration/Instructions-and-Rules.md | 198   | done   | 12 / 0 / 0 / 0 / 2                                     | 2                                                |
| specs/Shared-Agent-Configuration/LSP.md                    | 65    | done   | 6 / 0 / 0 / 0 / 1                                      | 0 (shared-home issue)                            |
| specs/Computer-Use/Computer-Use.md                         | 1356  | done   | 29 / 12 / 12 / 4 / 8 (15 planned or dup, 12 below bar) | 9                                                |
| specs/Computer-Use/GuiAssert-Substrate.md                  | 837   | done   | ~118 / 7 / 6 (5 planned) / 3 / 4                       | 5                                                |
| specs/Computer-Use/VM-Powered-Computer-Use.md              | 113   | done   | 9 / 1 / 1 (planned) / 0 / 0                            | 1                                                |
| specs/Computer-Use/Skills/Desktop-Automation.md            | 174   | done   | 22 / 0 / 0 / 0 / 0                                     | none (run-script gap filed under Agent-Cookbook) |
| specs/Computer-Use/Accessibility-Testing.md                | 250   | done   | 9 / 5 / 1 (planned: NVDA) / 0 / 0                      | 5                                                |
| specs/Computer-Use/Agent-Cookbook.md                       | 626   | done   | 14 / 3 / 0 / 0 / 0                                     | 3                                                |

## Findings

### specs/Internal/Threading-Model.md

Checked: the worked example against `crates/ah-core/src/workspace_terms_enumerator.rs`
(`spawn_refresh`, `Drop`, `INDEXER_DROP_TIMEOUT` = 5 s, `tracing::warn!`) — IMPLEMENTED as shown;
annotation coverage over `crates/` (`rg`); `.config/nextest.toml` for the strategy-3/4
`leak-timeout` overrides and `# ah-thread os_at_exit:` comments; enforcement (lint, CI LEAK check).

| Requirement                                                                                    | Class                                                           | Where                                                                                                       | Issue                                                                                                                   |
| ---------------------------------------------------------------------------------------------- | --------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| Intro / Rule 1: every spawn site carries an `ah-thread:` block (MUST)                          | MISSING                                                         | 3 matches in 1 file (`workspace_terms_enumerator.rs:293,314`) vs ~2000 spawn primitives in non-test sources | `issues/2026-12-10-only-one-file-carries-the-ah-thread-annotation-the-threading-model-requires-at-every-spawn-site.org` |
| § Enforcement: lint for unannotated sites; CI check mapping LEAK markers to `os_at_exit` sites | MISSING (spec calls the lint "future"; noted in the same issue) | no lint, no CI check; `.config/nextest.toml` has no `leak-timeout` override                                 | same issue                                                                                                              |

Not checked: Rule 2/3 per site (handle ownership and bounded `Drop` joins) — infeasible without
annotations to anchor on; Rule 5 (component specs list their spawn sites) beyond noting
`specs/TUI-Threading.md` exists.

### specs/Internal/IMPLEMENTATION-READINESS-CHECKLIST.md, Multi-OS-VM-Infrastructure-Architecture.md, ADR-macOS-Installation-Images.md, macOS-Multi-Version-Support.md

These are design/hand-off documents, most of whose content is proposal or research synthesis
(Lume, NixThePlanet, quickemu, NixVirt patterns; Python pseudocode; open questions), which is
not checkable against code and was not classified. Checked: every repository path, package name,
command and status claim against the tree — `crates/ah-harness-vm` (`VMConfig`, `vm_package`,
`ssh_port`, `wait_for_ssh`, tests `ubuntu_lifecycle`/`ubuntu_enrollment`/`windows_lifecycle`/
`darwin_lifecycle`) — IMPLEMENTED as described; `nix/vm-recipes/default.nix` (nixos-modules
`vm-images` import, Ubuntu/VirtIO/macOS packages, per-version SSH port 2225/2226/2227, VNC display
1/2/3, 50 GB disk, 4 GB build / 6 GB cached-boot memory, 2 CPUs, `admin/admin`) — IMPLEMENTED as
the macOS table states; `nix/packages.nix` `yaml-automation-runner` from nixos-modules —
IMPLEMENTED; Justfile `test-rust-single`, `test-rust`, `check`, `lint-rust`, `fmt-rust` —
present; `flake.nix` `osx-kvm` input — present; Tart adoption in `crates/ah-vm-lifecycle` et al.

| Requirement                                                                                                                                                                                   | Class       | Where                                                                                                                                               | Issue                                                                                                                                                         |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Checklist "Everything is in the repo" / Multi-OS § For Implementers, § References: `vendor/vm-research/**`, `IMPLEMENTATION_GUIDE.md`, `YAML-AUTOMATION-SCHEMA.md`, `configs/windows-11*.yml` | DIFFERS     | none of these paths exists                                                                                                                          | `issues/2026-12-10-the-internal-vm-docs-send-implementers-to-in-repo-reference-files-that-do-not-exist.org`                                                   |
| Multi-OS § Project Structure / § Migration Path, checklist M10-M15, macOS spec/ADR file locations: `fleets` repo, `nix/vm-recipes/{lib,builders,configs}`, Windows/macOS phases as future     | DIFFERS     | builders/fetchers/configs come from nixos-modules (`nix/vm-recipes/default.nix:62-67`); Windows/macOS VMs ship                                      | `issues/2026-12-10-the-internal-vm-docs-describe-a-fleets-repository-layout-and-future-windows-and-macos-phases-the-tree-has-moved-past.org`                  |
| ADR (ACCEPTED) rejects macOS-host / Virtualization.framework; Multi-OS 2026-05-31 update adopts Tart for macOS-on-macOS-host                                                                  | CONTRADICTS | Tart wired in `crates/ah-vm-lifecycle`, `ah-cloud-bootstrap`, `ah-cloud-vm`, `ah-vm-computer-use`                                                   | `issues/2026-12-10-the-accepted-macos-image-adr-rejects-the-macos-host-path-that-the-multi-os-vm-architecture-adopted-with-tart.org`                          |
| ADR/macOS spec reference URLs                                                                                                                                                                 | DIFFERS     | 8 lines mangled by `62ad288e58` auto-format; NixThePlanet and Lume URLs name other projects                                                         | `issues/2026-12-10-the-macos-adr-and-multi-version-spec-carry-mangled-reference-urls-and-point-nixtheplanet-and-lume-at-other-projects.org`                   |
| macOS spec "Status: Implemented", Ventura "working and tested", Tahoe "ready to build"                                                                                                        | DIFFERS     | no `macos-ventura-*` packages; `macos-tahoe-installassistant` hash is `lib.fakeSha256` (`nix/vm-recipes/default.nix:205`); tracker says M22 pending | `issues/2026-12-10-the-macos-multi-version-spec-says-implemented-for-ventura-and-tahoe-but-the-tree-has-no-ventura-packages-and-a-placeholder-tahoe-hash.org` |

Not checked: anything implemented in `metacraft-labs/nixos-modules` (the YAML automation engine,
`makeDarwinVM`, `run_offline.sh` disk detection, `fetch-installassistant.py` `VERSION_NAMES`, the
OOBE YAML configs) — outside this repository and this area's scope.

### specs/Computer-Use/VM-Powered-Computer-Use.md

Checked: `crates/ah-vm-computer-use` (RFB 3.8 codec and handshake in `rfb/`, VNC auth, Raw
encoding, `VncClient`, `input.rs` keysym typing/chords/pointer, `ocr/` with the Apple Vision
backend and the `Ocr` trait, `screen.rs` `Desktop::click_text`/`wait_text` with `MatchStrategy`,
`tart.rs` `--vnc-experimental` endpoint scraping, `main.rs` CLI) — transport, OCR interface,
framebuffer-pixel coordinate model, Tart integration and `click-text`/`wait-text` IMPLEMENTED.

| Requirement                                                                                            | Class                                                                                          | Where                                                    | Issue                                                                                                       |
| ------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------- | -------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- |
| § Primitive parity: `screenshot [--region]`, `ocr [--region]`, `drag`                                  | DIFFERS                                                                                        | CLI has no `drag` and no region option (`main.rs:88-95`) | `issues/2026-12-10-the-vm-computer-use-cli-has-no-drag-verb-and-no-region-option-for-screenshot-or-ocr.org` |
| § Integration surface: VM target as an `ah desktop` session backend (`--vm`, `VmVncTarget`, MCP tools) | MISSING (PLANNED)                                                                              | no crate depends on `ah-vm-computer-use`                 | PLANNED: `milestones/Computer-Use/VM-Powered-Computer-Use.milestones.org` VM4 (deferred, named gap)         |
| § OCR: Tesseract on non-Apple hosts                                                                    | IMPLEMENTED as an interface only (spec says "can slot in"); `default_backend` errors off macOS | `ocr/mod.rs:166`                                         | not an issue                                                                                                |

### specs/Computer-Use/Skills/Desktop-Automation.md

Checked every tool name in the Tier 1-3 and Session Management tables against
`desktop_mcp_tools()` (all 18 present), `ah desktop capture-pass` (`capture.rs` `CapturePlan`,
`CaptureRoute`, `CaptureStep` = key/type/click/action/wait, `screen` override, `--full-screen`,
`assets/captures/<screen>.png`, `data/captures.json` with `attachment` + `sourceCapture`,
single-colour and fully-transparent frame rejection) — all IMPLEMENTED. Rule 4's
`desktop_run_script` gaps are filed under Agent-Cookbook below.

### specs/Computer-Use/Accessibility-Testing.md

Checked: `crates/ah-cli/src/use_cmd/desktop/speech.rs` (`SpeechCaptureManager`, Linux Orca start,
macOS provider / notification backends, `sr-*` commands), `mcp_tools.rs` sr tool schemas,
`crates/ah-domain-types/src/speech_events.rs`, `fixtures/computer-use/speech-dispatcher/ah-agent-harbor.py`,
`fixtures/computer-use/speech-provider/`, milestones M2.g1-g3, M3.b1-b2, M4.b1.

| Requirement                                                                                                                                                        | Class             | Where                                                                                                                                      | Issue                                                                                                                                               |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| § Linux: production tap is a real speech-dispatcher module linked against `libspeechd_module`; generic module is debug-only; `desktop_sr_start` configures capture | DIFFERS           | Python stand-in registered via `sd_generic`; protocol acks missing, SET/AUDIO lines emitted as speech; sr-start does not configure speechd | `issues/2026-12-10-the-linux-speech-tap-is-a-python-stand-in-that-misreads-the-speech-dispatcher-module-protocol.org`                               |
| § MCP Tools: `desktop_sr_start {reader?}`, `desktop_sr_get_speech {since?, clear?}`, `desktop_sr_navigate {command}` with 11 commands                              | DIFFERS           | `mcp_tools.rs:410-462`; `NavigationDirection` has 3 values                                                                                 | `issues/2026-12-10-the-desktop-sr-mcp-tools-take-different-parameters-and-a-smaller-navigation-vocabulary-than-accessibility-testing-specifies.org` |
| § Assertions: `desktop_sr_assert_speech` matches a pattern (`Email*edit*required`)                                                                                 | DIFFERS           | case-insensitive substring (`speech.rs:1436-1440`)                                                                                         | `issues/2026-12-10-desktop-sr-assert-speech-matches-a-case-insensitive-substring-so-the-pattern-examples-in-accessibility-testing-never-match.org`  |
| § Unified Speech Event Schema (`kind` focus/announcement/alert/status/other, `ssml`, `metadata`)                                                                   | DIFFERS           | `SpeechEventKind` `navigation/announcement/alert/read_all/label/state`; `seq` added                                                        | `issues/2026-12-10-the-speech-event-schema-differs-from-the-normalized-schema-the-accessibility-testing-spec-defines.org`                           |
| § macOS: provider path on 14.5+, notification fallback below                                                                                                       | DIFFERS           | `MACOS_PROVIDER_MIN_VERSION = (13, 0)`                                                                                                     | `issues/2026-12-10-the-voiceover-speech-provider-is-auto-selected-from-macos-13-while-the-specs-reserve-it-for-14-5-and-later.org`                  |
| § Windows: NVDA `pre_speech` capture, NVDA 2025.3 floor, named pipe                                                                                                | MISSING (PLANNED) | no NVDA code                                                                                                                               | PLANNED: `milestones/Computer-Use/Computer-Use.milestones.org` M4.b1-M4.b3                                                                          |

Not checked: the macOS provider extension's Objective-C (`ah_speech_provider.m`) beyond its
socket/config contract; concurrency contract (M2.g3) — its tests are pending and need a live session.

### specs/Computer-Use/Agent-Cookbook.md

Checked every `Tool:`/`Parameters:` example against `desktop_mcp_tools()`/`mcp_input_to_request()`,
the `desktop_wait` grammar (`ElementFilter::parse`), and the `run-script` JS prelude
(`script_runner.rs`). `desktop_get_tree {app, max_depth}`, `desktop_find_elements {role, name,
state, app}`, `desktop_do_action {path, action, value}`, `desktop_focus`, `desktop_type`,
`desktop_key`, `desktop_get_text`, `desktop_drag {from, to}`, `desktop_screenshot {app, region}`,
`desktop_ocr {app}`, `desktop_launch {command, args}` — IMPLEMENTED as used.

| Requirement                                                                                                      | Class                     | Where                                                                                                     | Issue                                                                                                                                      |
| ---------------------------------------------------------------------------------------------------------------- | ------------------------- | --------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------ |
| `desktop_wait` conditions `element_exists(...)`, `not(...)`, `text_contains(...)`, `state_equals(...)`           | DIFFERS (vacuous success) | `elements.rs` `ElementFilter::parse` drops unparsed parts; empty filter matches the root                  | `issues/2026-12-10-desktop-wait-succeeds-at-once-for-any-condition-it-cannot-parse-including-every-condition-the-agent-cookbook-shows.org` |
| § Multi-Step Workflow with Script: `desktop.launch`, `desktop.wait`, positional `set_value`, `screenshot({app})` | DIFFERS                   | prelude lacks launch/wait; the native (Appium) prelude's `doAction` returns success for unhandled actions | `issues/2026-12-10-the-run-script-desktop-api-lacks-launch-and-wait-and-reports-success-for-actions-it-does-not-perform.org`               |
| `desktop_click {coordinate}`, `desktop_scroll {coordinate}`, `name: "Save*"`                                     | DIFFERS                   | tools take `x`/`y`; names match by substring                                                              | `issues/2026-12-10-the-agent-cookbook-passes-coordinate-arrays-and-wildcard-names-that-the-desktop-tools-do-not-accept.org`                |
| Screen-reader section (`command`, `clear`, pattern asserts)                                                      | DIFFERS                   | same as Accessibility-Testing                                                                             | covered by the Accessibility-Testing issues                                                                                                |

### specs/Shared-Agent-Configuration: Permissions, Agent-Sandbox, Hooks, Commands, Subagents, Instructions-and-Rules, LSP

Sub-agent audit (max effort), merged here. Code read: `crates/ah-config-types/src/agent_config/{schema,validate,resolve,mod}.rs`;
`crates/ah-agents/src/agent_config/{permissions,agent_sandbox,hooks/*,commands,subagents,tools,instructions,rules,lsp,delivery,session_settings,keyed_files,report}.rs`;
all adapters (claude, codex, gemini, cursor, grok, muse, opencode, copilot, qwen, amp, antigravity, minimax_code, goose);
`crates/ah-cli/src/{agent_config_launch,agent_hook}.rs`, `agent/start.rs`; facet records in
`crates/ah-scenario-format/src/agent_question/config_facet*`; tests `agent_config_sac_m{5,6,7,11}.rs`.

| Requirement                                                                                                                                     | Class                    | Where (@3ea0520f)                                              | Issue / DUP / PLANNED                                                                                                                                                                           |
| ----------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------ | -------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Agent-Sandbox l.89: Cursor CLI `--sandbox enabled\|disabled` (also Cursor `--add-dir`, MiniMax `--max-steps`/`--timeout`)                       | DIFFERS **SECURITY**     | `cursor.rs` / `minimax_code.rs` never read `agent_config_args` | `issues/2026-12-10-the-cursor-cli-and-minimax-code-launchers-drop-the-agent-config-launch-arguments-the-report-calls-delivered.org`                                                             |
| Agent-Sandbox l.39/42/84: defaults `workspace-write`/`off`, Claude `strictAllowlist`                                                            | DIFFERS **SECURITY**     | `agent_sandbox.rs` `set_fields`: unset field gets no line      | `issues/2026-12-10-an-agent-sandbox-table-that-leaves-network-unset-does-not-deliver-the-spec-default-off.org`                                                                                  |
| Agent-Sandbox l.91: Grok `[sandbox] profile` + generated `sandbox.toml`                                                                         | DIFFERS                  | `agent_sandbox.rs:811` profile selected, file never written    | `issues/2026-12-10-grok-gets-a-sandbox-profile-that-is-never-written-when-the-agent-sandbox-table-sets-no-network-or-paths.org`                                                                 |
| Hooks l.35-40: repository `enabled = false` toggle of a trusted layer's hook                                                                    | UNSPECIFIED **SECURITY** | `resolve.rs:953` applied without consent, no report line       | `issues/2026-12-10-a-repository-layer-can-switch-off-a-trusted-layers-hook-with-enabled-false-without-consent.org`                                                                              |
| I&R l.95-99 (Gemini system settings unusable) vs Session-Settings/Agent-Specific/Agent-Sandbox delivering via `GEMINI_CLI_SYSTEM_SETTINGS_PATH` | CONTRADICTS              | `session_settings.rs:831`, `agent_sandbox.rs:537-568`          | `issues/2026-12-10-instructions-and-rules-says-gemini-cli-skips-a-session-owned-system-settings-file-the-other-pages-deliver-gemini-values-through.org`                                         |
| I&R l.59-61 "session-private" vs README rule 2 shared managed home (instructions, rules, LSP, agent sandbox, commands, subagents)               | CONTRADICTS **SECURITY** | `delivery.rs:317`, `keyed_files.rs:364-389`, `lsp.rs:189-208`  | `issues/2026-12-10-what-one-session-delivers-into-an-agents-shared-managed-home-reaches-the-agents-concurrent-sessions.org`                                                                     |
| Permissions l.92-93: rule on a missing tool "delivered with nothing to govern"                                                                  | DIFFERS (minor)          | `permissions.rs:2455-2475` reports `partial`                   | not filed (below bar)                                                                                                                                                                           |
| Permissions l.47-48: single leading `/` path rule                                                                                               | UNSPECIFIED              | `permissions.rs:601-621`                                       | not filed (Claude behaviour unmeasured)                                                                                                                                                         |
| Permissions l.54-58: looser approval-mode under a third-party grant                                                                             | DUP                      | `resolve.rs:913`                                               | sibling claim (README.md:477), filed by part 1                                                                                                                                                  |
| Hooks l.97-102: untrusted snapshot is a deny                                                                                                    | DUP                      | `shim.rs:100`                                                  | `issues/2026-12-10-cli-agent-config-md-says-a-refused-hook-snapshot-is-always-a-deny-but-hooks-md-and-the-shim-let-a-non-blocking-event-proceed.org` (ah-cli-a)                                 |
| Hooks l.253-256: Gemini `GEMINI_CLI_TRUST_WORKSPACE`; Muse `--trust-workspace`; Antigravity CLI hooks                                           | DUP                      | `gemini.rs:1224`, `muse.rs`                                    | `issues/2026-12-04-headless-gemini-launches-trust-the-whole-workspace-*`, `issues/2026-12-04-muse-launches-always-pass-trust-workspace-*`, `issues/2026-12-06-agy-runs-no-hooks-json-handler-*` |
| Commands l.209: example feature set `{arguments, positional}` vs analyser `{positional}`                                                        | CONTRADICTS (editorial)  | `validate.rs` `scan_dollar`                                    | not filed                                                                                                                                                                                       |
| Commands l.88-108: command as launch prompt                                                                                                     | PLANNED / DUP            | `agent_config_launch.rs:491`                                   | SAC-M8; `issues/2026-12-08-a-launch-prompt-that-is-a-command-loses-its-arguments-behind-the-session-preamble.org`                                                                               |
| Commands l.146-149: absolute Extension `prompt_file`                                                                                            | DUP                      | `mod.rs:244-277`                                               | `issues/2026-12-07-a-repository-layers-file-reference-can-read-any-host-file-into-the-agents-prompt-without-consent.org`                                                                        |
| Subagents l.110-121: model tiers                                                                                                                | DUP / PLANNED            | `model_tiers.rs`                                               | `issues/2026-12-07-the-shipped-model-tiers-leave-out-codex-*`; SAC-M14                                                                                                                          |
| I&R: Antigravity CLI drops a rule against a stand-in provider                                                                                   | DUP                      | —                                                              | `issues/2026-12-09-antigravity-cli-omits-a-delivered-rule-when-run-against-a-stand-in-provider.org`                                                                                             |
| GUI launcher rows (Cursor, Antigravity, ...)                                                                                                    | PLANNED                  | facet `unverified`                                             | SAC-M9                                                                                                                                                                                          |

Not filed: `launcher_approval` treats Codex `exec` without `unrestricted` as `AgentDefault` (stricter outcome
only); the generated OpenCode plugin answers allow when the shim cannot be spawned (same as every
command-hook agent when `ah` cannot start). Not checked: agent behaviour the findings depend on is
quoted from the repository's own measurements (Claude 2.1.322, Gemini 0.68.0, Grok 1.0.77), not
re-measured; third-party agent sources are not in the tree; facet records were sampled per concept.

### specs/Shared-Agent-Configuration: README, Session-Settings, Agent-Specific

Sub-agent audit (max effort), merged here. README: SAC-AREQ1-5, concept index vs
`schema.rs`, merge rules (`resolve.rs`), names/aliases, implicit Extension, delivery rules 1-3,
`info/exclude`, teardown (`delivery.rs`), launch report (`report.rs`, `agent_config_launch.rs`),
security-critical keys, consent, third-party grant floor (`GrantFloor`), and all 56 named tests exist.
Session-Settings: key validation, model tiers, effort native forms vs facet records, `env` refusal
table, context exclusion (`deny_glob`), behaviour switches (spot checks), terminal presentation,
launch-mode rule, Claude `--settings` merge, Gemini/OpenCode/Amp session files, keyed-file link checks.
Agent-Specific: agent/GUI tables, reserved names, key classes (`SPECIFIC_KEYS`, `apply_specific`),
approval-mode enums, native pass-through and `LAUNCHER_OWNED_NATIVE`, facet `agent_specific.rs`.

| Requirement                                                                                                                          | Class                    | Where (@3ea0520f)                                                   | Issue / DUP / PLANNED                                                                                                                                      |
| ------------------------------------------------------------------------------------------------------------------------------------ | ------------------------ | ------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| README § Delivery l.342-346: teardown removes only what delivery created; links refused                                              | DIFFERS **SECURITY**     | `delivery.rs:672-702` (`teardown`, no link re-check)                | `issues/2026-12-10-agent-config-teardown-deletes-through-a-directory-the-agent-replaced-with-a-symbolic-link-security.org`                                 |
| README § Security l.477-482: under a grant, invoking user's flags/env/`--config` refused                                             | DIFFERS **SECURITY**     | `resolve.rs:913-942`; `policy_floor.rs` (`LatticeOnly`)             | `issues/2026-12-10-under-a-third-party-grant-the-invoking-users-own-input-can-loosen-agent-configs-approval-mode-and-dangerous-command-guard-security.org` |
| README § Security l.458-464: repository toggle restoring a `!{…}` command needs consent                                              | DIFFERS **SECURITY**     | `resolve.rs:2239`; `commands.rs:116, 966-987`                       | `issues/2026-12-10-a-repository-toggle-restores-a-disabled-prompt-file-shell-command-without-consent-security.org`                                         |
| Agent-Specific l.173-184, 285-288 vs Session-Settings l.150-170: launcher-owned credentials/proxy never delivered                    | CONTRADICTS **SECURITY** | `launcher_owned.rs:25-37`; `native.rs:119`; `claude.rs:1214-1226`   | `issues/2026-12-10-claude-codes-native-pass-through-can-set-the-proxy-and-credential-variables-that-agent-config-env-refuses-security.org`                 |
| README l.499-508 (SAC-AREQ3): skills and MCP servers delivered                                                                       | MISSING (no milestone)   | `pending.rs:106-108`; `mod.rs:303`                                  | `issues/2026-12-10-skills-and-mcp-servers-declared-in-agent-config-are-never-delivered-and-no-milestone-schedules-them.org`                                |
| README l.215-216, 248-254: skills/mcp-servers/instructions take `agents`                                                             | CONTRADICTS              | `schema.rs:384, 444, 471`                                           | `issues/2026-12-10-the-sac-specs-give-skills-mcp-servers-and-instructions-an-agents-field-the-schema-refuses.org`                                          |
| Session-Settings l.166-168 / README l.404-408: only `[agent-config]` dropped vs Configuration.md layer all-or-nothing                | CONTRADICTS              | `config-core/src/loader.rs:214`; `lib.rs:568-623`                   | `issues/2026-12-10-an-invalid-agent-config-value-drops-the-whole-configuration-layer-not-just-its-agent-config-section.org`                                |
| Session-Settings l.174-197: gitignore patterns → deny globs                                                                          | DIFFERS                  | `session_settings.rs:1139-1173` (`deny_glob`)                       | `issues/2026-12-10-context-ignore-patterns-with-a-non-leading-slash-match-nothing-in-amp-and-only-the-workspace-root-elsewhere.org`                        |
| Agent-Specific l.106-108: keyed maps follow named-item toggle rules                                                                  | DIFFERS                  | `resolve.rs:1531-1572`; `agent_specific.rs:282`                     | `issues/2026-12-10-an-enabled-only-entry-of-an-agent-specific-keyed-map-replaces-the-definition-it-should-restore.org`                                     |
| README l.189-193 `ah-lib://`/`ah-db://` file references vs Commands l.147 "not resolved yet"                                         | CONTRADICTS (editorial)  | `mod.rs:241`                                                        | not filed                                                                                                                                                  |
| README status l.13-18 "other concepts unsupported until their milestones" (stale)                                                    | CONTRADICTS (editorial)  | —                                                                   | not filed                                                                                                                                                  |
| Agent-Specific rows l.396/416/452/463 ("neutral modes, plus …") vs l.119-130                                                         | CONTRADICTS (editorial)  | `schema.rs:1424-1483`                                               | not filed                                                                                                                                                  |
| Agent-Specific l.136-138: native-files id list omits Grok `sandbox`                                                                  | CONTRADICTS (editorial)  | `schema.rs:1051`                                                    | not filed                                                                                                                                                  |
| SAC-AREQ5 facet-diff upkeep; SAC-AREQ1/3 observed in real agents; tiers from world data                                              | PLANNED                  | upkeep workflow stubbed; `agent_config_sac_m8.rs`; `model_tiers.rs` | Capability-Upkeep milestones; SAC-M8/M9/M13/M14                                                                                                            |
| README l.353-357 never write user's home (Extension pieces)                                                                          | DUP                      | `claude.rs:1661`, `codex.rs:2386`, `gemini.rs:1147`                 | claims by 3p-a / ah-3p-b                                                                                                                                   |
| Repository file references; trust gate wider than one value; Copilot model; Cursor/MiniMax args; Gemini system settings; shared home | DUP                      | —                                                                   | 2026-12-07 file-reference issue; 2026-12-04 Gemini/Muse trust issues; 2026-12-08 Copilot model issue; part-2 issues above                                  |

Not filed: every `ah <agent>` launch probes the agent version because the defaults layer always
carries `agent-config.model-tiers` (latency only). Not checked: real agent effects (Claude settings
`env` precedence, Amp glob matching, OpenCode empty formatter), `docs/research/` measurements beyond
spot checks, DB-fragment layers through `parse_layer`.

### specs/Computer-Use/Computer-Use.md

Sub-agent audit (max effort), merged here. Code read: `crates/ah-cli/src/use_cmd/desktop/*`
(`mcp_tools`, `mcp_server`, `mcp_exec`, `substrate*`, `script_runner`, `session`, `lifecycle`,
`capture`, `ocr`, `convenience`, `elements`, `tree`, `doctor`, `daemon_input`, `provider`,
`appium_manager`, `macos_isolated`, `macos_substrate`, `login_session_cmd`, `browser_profile`,
`linux_*`), `ah-domain-types` desktop types,
`ah-core`/`ah-server` `desktop_input.rs`, `ah-desktop-guiassert/src/mapping.rs`, `agent/start.rs`,
`task.rs`, `browser.rs`, `request_attention.rs`, `tests/computer-use/*`, milestones (Computer-Use,
GuiAssert-Desktop-Substrate, Agent-Driven-Acquisition-Gaps), the macOS executor workflow,
`install/install.sh`, `nix/package-sets/computer-use.nix`.

| Requirement                                                                                                                                                                                                                                                                                                     | Class                                                         | Where (@3ea0520f)                                                                                  | Issue / DUP / PLANNED                                                                                                                                                |
| --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| § CLI Interface 87-106, § Convenience 211/230/234 (`ah desktop <script>`, `launch --wait-for-window`, `find --role button`)                                                                                                                                                                                     | DIFFERS                                                       | `desktop/mod.rs:70-84`; `convenience.rs:27-54`; `mapping.rs:42`                                    | `issues/2026-12-10-the-computer-use-cli-examples-omit-run-script-pass-launch-an-unknown-option-and-search-for-a-role-no-element-has.org`                             |
| § MCP Tools 257-258, 286-287: `coordinate:[x,y]`, region as corners                                                                                                                                                                                                                                             | DIFFERS                                                       | `mcp_tools.rs:181-210, 301-333, 649-679`                                                           | `issues/2026-12-10-the-computer-use-mcp-table-gives-click-and-scroll-a-coordinate-array-and-regions-as-corners-while-the-tool-schemas-take-x-y-and-width-height.org` |
| § Session Mgmt / § macOS sessions: N `agent-harbor-N` account logins vs measured one console session per VM guest                                                                                                                                                                                               | CONTRADICTS (awaiting decision)                               | `macos_isolated.rs:6-22`; M0.c/M3.c                                                                | `issues/2026-12-10-computer-use-specifies-macos-desktop-sessions-as-n-agent-harbor-account-logins-but-m0c-and-m3c-measured-one-console-session-per-vm-guest.org`     |
| DMI-AREQ1 471: M3.c contract test still requires in-process MCP execution that GA7 forbids                                                                                                                                                                                                                      | DIFFERS                                                       | `tests/computer-use/e2e_macos_isolated_session_cli_and_mcp_contract_match.sh`; `mcp_exec.rs:38-71` | `issues/2026-12-10-the-m3c-cli-and-mcp-contract-test-still-requires-the-mcp-server-to-run-desktop-verbs-that-ga7-made-it-refuse.org`                                 |
| Tier 2.5 280, § Human-attention handoff 1061-1080: `ah.desktop.pacing`, `ah.requestHumanAttention` in scripts                                                                                                                                                                                                   | MISSING (M8.b/M9 marked completed)                            | `script_runner.rs`, `substrate_runner.rs`; `request_attention.rs:583` uncalled                     | `issues/2026-12-10-desktop-scripts-get-no-ah-global-so-request-human-attention-and-the-pacing-helper-are-missing-while-m8b-and-m9-are-marked-completed.org`          |
| § Execution modes 416: a `local` session is announced at start                                                                                                                                                                                                                                                  | DIFFERS                                                       | `session.rs:1363-1399`; `substrate_session.rs` (none)                                              | `issues/2026-12-10-a-local-desktop-session-is-announced-only-in-the-lifecycle-host-log-and-never-on-the-guiassert-substrate.org`                                     |
| § Session Recording 983: automatic for agent sessions                                                                                                                                                                                                                                                           | MISSING (no milestone)                                        | `agent/start.rs`, `lifecycle.rs`                                                                   | `issues/2026-12-10-agent-desktop-sessions-are-never-recorded-although-computer-use-says-recording-runs-automatically-and-no-milestone-schedules-it.org`              |
| § Remote Desktop: RustDesk WebUI path / noVNC diagnostic vs Interactive-Login-Requests.md noVNC logins                                                                                                                                                                                                          | CONTRADICTS (awaiting decision)                               | `login_session_cmd.rs:16-26`; `browser_profile.rs:194-197`                                         | `issues/2026-12-10-computer-use-makes-rustdesk-the-webui-intervention-path-and-novnc-a-diagnostic-while-interactive-login-requests-serves-logins-through-novnc.org`  |
| § Appium Topology 812: dead Appium restarted automatically                                                                                                                                                                                                                                                      | DIFFERS (M1.e marked done on an unused stub)                  | `provider.rs:394-405`; `appium_manager.rs`                                                         | `issues/2026-12-10-a-dead-appium-server-is-not-restarted-automatically-as-computer-use-says-and-m1e-marks-automatic-restart-done-on-a-test-of-an-unused-stub.org`    |
| Executor/OS targeting 166-202; `with_desktop_*` MCP tools and `session?`; `desktop_mouse_move`; capability-missing payload 778; capability discovery values; agent/task desktop integration 319-359; DMI-AREQ1 open items; macOS/Windows scripts, NovaWindows, RustDesk macOS, login continuation macOS/Windows | MISSING / DIFFERS (PLANNED)                                   | various                                                                                            | PLANNED: Computer-Use M6.a, M2.d, M1.a2, M8.a, M0.f, M7.a2, GA5a, GA7, GA8, AQ7, AHE-M4/PKG-AREQ11, `M3.*`, `M4.*`, M5.c/d                                           |
| `desktop_wait` grammar; script API launch/wait; screen-reader rows                                                                                                                                                                                                                                              | DUP                                                           | —                                                                                                  | the 2026-12-10 cookbook and screen-reader issues above                                                                                                               |
| Native-only Tier 3/Tier 1 `app` handling; `desktop_sr_*` always listed; skill file embedding; `ELECTRON_RUN_AS_NODE`; Appium/RustDesk bundling; `install.sh --with-computer-use/--full`; "Appium everywhere" vs GuiAssert default; `mock` backend; unknown `AH_DESKTOP_SESSION_BACKEND`; extra MCP tools        | DIFFERS / CONTRADICTS / UNSPECIFIED (stale text or below bar) | see agent report                                                                                   | not filed: proposed spec corrections                                                                                                                                 |

Corrections applied to this audit's own earlier issues after the Computer-Use.md read (same branch,
separate commit): the `desktop_wait` issue is scoped to the CLI verb (MCP `desktop_wait` is refused
on GuiAssert and only described on native); the run-script issue's "success for actions not
performed" holds on the native prelude only (the GuiAssert prelude refuses unmapped actions; the
missing launch/wait and positional-value drop hold on both); the cookbook issue's coordinate half
is a duplicate of the MCP-table issue, because Computer-Use.md's own table says `coordinate`.

Not checked: anything needing a Mac, Windows or a live desktop (TCC, RustDesk, recording output,
OCR accuracy, DMI-AREQ1 NEEDS-LIVE items); depth of DMI-AREQ1 authorization beyond GA7's status and
test presence; WebUI/Electron only via object-store grep.

### specs/Computer-Use/GuiAssert-Substrate.md

Sub-agent audit (max effort), merged here. Code read: `crates/ah-desktop-guiassert`
(argv, CLI and serve transports, error mapping, contract parsing, role/key mapping, regions, scroll
units, vision verbs, input lock, busy retry, fixture contract tests); `ah-cli` `substrate.rs`,
`substrate_session.rs`, `substrate_runner.rs`, `substrate_pacing.rs`, `elements.rs`, `session.rs`,
`lifecycle.rs`, `capture_blocks.rs`, `ah-screen-activity`, `agent/start.rs` `envUnset`; from the
object store `flake.nix`/`flake.lock` (GuiAssert pinned `09ce0ce`), `nix/`, Justfile, `ci.yml`, GA milestones.

| Requirement                                                                                                                                                                                    | Class                                  | Where (@3ea0520f)                                                                  | Issue / DUP / PLANNED                                                                                                                           |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------- | ---------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| L164-168 `find`/`element`/`text`/`wait` rows vs § Routed in GA3 L306-313                                                                                                                       | DIFFERS (+ internal contradiction)     | `substrate.rs:513` (no `--app` → `tree --focused`); `elements.rs`                  | `issues/2026-12-10-on-the-guiassert-substrate-desktop-element-text-and-wait-see-only-the-focused-application.org`                               |
| L160 `launch`: AH decides argv/env (Chromium accessibility switches); C11 `--env`                                                                                                              | DIFFERS                                | `substrate.rs:1056-1069` sends `env: Vec::new()`                                   | `issues/2026-12-10-ah-desktop-launch-on-the-guiassert-substrate-drops-the-chromium-accessibility-switch-and-environment.org`                    |
| L293-296 remote view attaches to the display named by `Session.env`                                                                                                                            | DIFFERS (security-relevant)            | `session_remote_view.rs:639`; `wayvnc_provider.rs:348-460`                         | `issues/2026-12-10-a-wayvnc-session-remote-view-attaches-to-the-display-of-the-shell-that-starts-it-not-to-the-sessions-display.org`            |
| L739-759 correctness gate runs `e2e_ah_desktop_*_via_guiassert`; bump rule L723-724                                                                                                            | DIFFERS                                | Justfile:1595-1623; `ci.yml`                                                       | `issues/2026-12-10-the-guiassert-ci-gate-does-not-run-the-routing-tests-of-the-linux-default-substrate.org`                                     |
| L674/L251-253 `AH_GUIASSERT_STATE_DIR` default; L600-604 private directory                                                                                                                     | UNSPECIFIED **SECURITY**               | `session.rs:340-345, 456-466` (`/tmp/ah-desktop-session-metadata`, no owner check) | `issues/2026-12-10-desktop-session-metadata-and-guiassert-state-default-to-a-shared-tmp-directory-that-is-used-whoever-created-it-security.org` |
| L538-540 remedy carried unchanged; L132-135 restart after protocol error; L615-617 SIGTERM on cancel; L605-606 motion start at primary-display centre                                          | DIFFERS / MISSING (minor)              | `error.rs:229-300`; `serve.rs:761-850`; `client.rs:281`; `substrate_pacing.rs:277` | not filed (below bar / no caller)                                                                                                               |
| L314-319 MCP tools outside GA3 refused; `with_desktop_*`, `desktop_mouse_move`; `macos-isolated` kind; tree-then-OCR fallback; M11 `window-focus`; macOS/Windows default flips; native removal | PLANNED                                | —                                                                                  | GA5a Outstanding, GA5b/GA5c/GA6, `Agent-Harbor-GUI.plan.org:443-444`                                                                            |
| L155/L694 `doctor --request-permissions` → `permissions --request` vs CLI/desktop.md, CLI/repo.md                                                                                              | CONTRADICTS / PLANNED                  | `desktop_check.rs:71-89`                                                           | GA8 pending operator decisions                                                                                                                  |
| Computer-Use.md L62-68/L277/L1169 Linux stack (Appium, AT-SPI WebDriver, `wlrctl`/`wtype`)                                                                                                     | CONTRADICTS (stale in Computer-Use.md) | —                                                                                  | not filed (settled by dated GA5a decision)                                                                                                      |
| Status header "awaiting review", `ah-desktop-guiassert (☐)`, flake comment "OPT-IN"                                                                                                            | stale text                             | —                                                                                  | not filed                                                                                                                                       |
| `AH_GUIASSERT_SOCKET` without `serve` transport; no client deadline without `--timeout-ms`                                                                                                     | UNSPECIFIED (low)                      | `config.rs:150-158`; `client.rs:235-237`                                           | not filed                                                                                                                                       |

Not checked: GuiAssert's own side beyond a local Nix-store copy not tied to `09ce0ce`; runtime
behaviour; macOS/Windows paths beyond reading; CI platform matrix; `tests/computer-use` scripts (spot checks).
