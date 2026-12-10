# Threat audit tm-ah-browser: browser automation, run-script, CDP and logged-in profiles (2026-12-10)

<!-- cspell:ignore neutralised -->

Session `tm-ah-browser`, light mode, code reading only.
Nothing was built, run or probed.

## Tips

- agent-harbor `agents` read at **b52caa772a** (`b52caa772a5556dadb844334f119e74e78000b84`,
  2026-12-10 20:48 +0200). The brief named f358c1fb7f, which is an ancestor.
- Re-checked before filing against `agents` at **daf6460d2b**. No issue filed
  in between covers these defects, and none of the cited code files changed.

## Surfaces read

Read in full at b52caa772a, unless marked "parts":

- **`ah browser`**: `crates/ah-cli/src/browser.rs`, `browser_host.rs`,
  `browser_guest.rs`, `browser_handoff.rs`, `browser_captcha.rs`,
  `browser_session.rs`, `browser_engine.rs`, `browser_profile_lock.rs`,
  `browser_site_pack.rs`, `browser_site_pack_health.rs`,
  `browser_real_sites.rs`, `browser_real_sites_schedule.rs`,
  `browser_profiles/`.
- **The four runtimes**: `browser_local_runtime.js`,
  `browser_playwright_runtime.js`, `browser_usage_runtime.js`,
  `browser_real_sites_flow.js`.
- **Run-script, desktop and daemon**: `crates/ah-cli/src/use_cmd/desktop/`
  (`script_runner.rs`, `substrate_runner.rs`, `mcp_tools.rs`,
  `browser_profile.rs`, `login_session_cmd.rs`; `session.rs` and
  `actions.rs` in parts), `crates/ah-cli/src/daemon/browser_page_collector.rs`,
  `crates/ah-cli/src/extensions/site_pack.rs` (`gateway.rs` header and
  approved-call environment only).
- **CDP**: `crates/ah-cli/src/credentials/cdp_consent.rs`, `login.rs` (parts),
  `enroll.rs`, `usage_refresh.rs`; `crates/ah-credentials/src/cdp_mint.rs`,
  `cdp_login.rs`, `cdp_enrollment.rs`; `crates/agent-browser-profiles*/`;
  `crates/ah-browser-detect/`; every `remote-debugging` /
  `DevToolsActivePort` / `connectOverCDP` site
  (`rg -n 'remote-debugging|DevToolsActivePort|connectOverCDP|ws://127'`).
- **Launch**: `crates/ah-cli/src/cloud_coding.rs` (Electron spawn and eval
  paths), `crates/ah-cli/src/display_session.rs`,
  `crates/ah-core/src/nodejs_interpreter.rs` (via `git show`).
- **Electron (parts)**: `electron-app/src/main/index.ts` (automation mode),
  `automation-rpc.ts` (session open, eval, cookies, egress policy, DevTools
  port), `real-chromium.ts`, `setup-browser.ts`,
  `browser-automation/script-sandbox.ts`, `remote-view.ts`,
  `daemon-ports.ts`, `egress-proxy.ts`, `voice/voice-browser.ts` (launch
  options only), `automation-shell.ts`.
- **Sandbox hiding, read to decide reachability (parts, `git show`)**:
  `crates/ah-domain-types/src/{browser_stores,agent_harbor_state,workspace}.rs`,
  `crates/ah-automation-sessions/src/lib.rs`, `crates/sandbox-core`,
  `crates/sandbox-fs`, `crates/sandbox-net`, `crates/ah-sandbox-macos/src/lib.rs`,
  `crates/ah-cli/src/sandbox.rs`, `crates/ah-cli/src/agent/{start,data_source_grant}.rs`,
  `crates/ah-proc-contain/src/server_secrets.rs`,
  `crates/ah-rest-server/src/{browser_hosts,handoff_view_proxy,endpoint_brokers}.rs`.

## Model and spec sections checked

- `docs/Security-Review-Threat-Model.md`: assets, trust boundaries, threat
  actors, Local Credential Storage invariants, objective 2.
- `specs/Credential-Threat-Model.md`: T4 (T4a, T4b-1..4), T5, controls 7, 11
  and 15.
- `specs/Browser-Automation/README.md` (remote display, CDP screencast,
  Electron profile model), `Browser-Command.md` (Instance Lifecycle, durable
  host Transport, Site modes, From inside a sandbox table, Sandboxing and
  safety), `Codex.md`, `Codex-Testing.md`.
- `specs/CLI/browser.md`; `specs/Agent-Browsers/Agent-Browser-Profiles.md`
  (names, cookie encryption, security notes);
  `specs/Browser-Session-Migration.md` § Security;
  `specs/Credential-Automation*.md` (CDP sections).
- Cross-checked: `specs/Email-Login-Link-Forwarding.md` § Launch and transport;
  `specs/Interactive-Login-Requests.md` APR-AREQ6;
  `specs/Sensitive-Data-Sources.md` § Session availability;
  `specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.2;
  `specs/Automation-Session-Lifecycle.md` hardening.

## Method

Two sweep readers worked in parallel. Reader one covered host, guest,
handoff, captcha, session, page collector and remote view. Reader two covered
scripts, site packs, profiles and CDP credential flows. The auditor traced
the Electron CDP and sandbox switches directly. Every filed finding was then
re-read at the tip by a separate confirmer, which agreed on the defect,
the actor's reach and the severity. One confirmer covered A–D and another
covered E–G. Candidates that were not confirmed, or were confirmed only at
low severity, are listed under Deferred.

## Findings (filed, confirmed)

Ranked by what a listed actor gains.

| #   | Severity | Actor              | Live?                                              | Finding                                                                                                                                                                                                                             | Issue                                                                                                                                                          |
| --- | -------- | ------------------ | -------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | high     | —                  | —                                                  | a security record held until its fix lands                                                                                                                                                                                          | —                                                                                                                                                              |
| 2   | high     | —                  | —                                                  | a security record held until its fix lands                                                                                                                                                                                          | —                                                                                                                                                              |
| 3   | high     | —                  | —                                                  | a security record held until its fix lands                                                                                                                                                                                          | —                                                                                                                                                              |
| 4   | high     | —                  | —                                                  | a security record held until its fix lands                                                                                                                                                                                          | —                                                                                                                                                              |
| 5   | medium   | —                  | —                                                  | a security record held until its fix lands                                                                                                                                                                                          | —                                                                                                                                                              |
| 6   | medium   | Another local user | Live on shared Linux (desktop default on every OS) | The `ah browser run-script` default artifact directory sits in the shared temp directory with umask modes. The `ah desktop run-script` default is a fixed directory in the shared temp directory that another user can create first | [issue](../../issues/2026-12-10-browser-and-desktop-run-script-write-captures-of-logged-in-pages-to-a-shared-temp-directory-other-users-can-read-security.org) |

Each was reported to the audit manager on confirmation, and is claimed
as `tm-ah-browser`.

## Deferred (ranked; not filed)

1. **Script backend on the Linux base image**: HELD, fix pending. `<!-- 4b: neutralised -->`
2. **Site-pack confinement**: HELD, fix pending. `<!-- 4b: neutralised -->`
3. **Credential login DevTools port**: HELD, fix pending. `<!-- 4b: neutralised -->`
4. **Browser helper environment scrubbing**: HELD, fix pending. `<!-- 4b: neutralised -->`
5. **Durable host connection handling**: HELD, fix pending. `<!-- 4b: neutralised -->`
6. **A run on a kept instance outlives session end, network narrowing and
   `instance kill`** (`browser_session.rs:1231-1235`; `browser.rs:4267-4281`;
   `browser_host.rs:773-778`). The second reader confirmed the mechanism but
   bounded it at about 5 minutes (`MAX_SCRIPT_TIMEOUT_MS`, `site-modes.ts:600`),
   not the 24 h the route allows. The profile lock is released while the old
   Electron still runs. Low.
7. **Discovery-directory hardening required by Automation-Session-Lifecycle.md:168-197
   is absent.** `create_dir_all` sets no mode; `File::create` follows
   symlinks and gives 0644; reads have no owner or mode check; there is no
   `capability_token` field (`ah-automation-sessions/src/lib.rs:84-103`,
   `488`, `514`, `523`). Latent: Linux fails closed without
   `XDG_RUNTIME_DIR`. Low.
8. **Cookie access by site mode**: HELD, fix pending. `<!-- 4b: neutralised -->`
9. **`ah browser eval` prints page-controlled strings raw to the terminal**
   (`browser.rs:3663-3664`), which allows terminal escape injection from a
   page. Low.
10. **`ah desktop type` puts the typed text in argv**
    (`use_cmd/desktop/actions.rs:79-81`, `1223`). GuiAssert-Substrate.md:574-581
    forbids this. Low; adjacent to scope.
11. **The `ah desktop` browser-profile root falls back to
    `/tmp/agent-browser-profiles` when `HOME` is unset**
    (`use_cmd/desktop/browser_profile.rs:240`). Latent. Low.
12. **Captcha overcharge audit and provider suspension (approved 2026-12-03)
    are not implemented.** `settle` records the reported cost
    (`browser_captcha.rs:389-406`). Low; spec drift.
13. **macOS agent-start sandbox network deny**: HELD, fix pending. `<!-- 4b: neutralised -->`

**Already recorded (evidence only):**

- The 2026-11-16 record on the voice browser running provider pages without
  Chromium's sandbox: `launchRealChromiumContext` (`real-chromium.ts:270-283`) also leaves
  `chromiumSandbox` unset for `ah ask --browser` and the forwarding-setup
  window.
- The 2026-12-10 record on desktop session metadata and GuiAssert state
  defaulting to a shared temp directory: the desktop session metadata half of
  filed finding 6.

## Checked and found sound

- **Remote view**: a `randomBytes(32)` token compared with `timingSafeEqual`;
  exact `Host` and WebSocket `Origin` checks; CSP and `X-Frame-Options`;
  input validated and clamped.
- **Daemon view proxy**: Host allowlist, `Origin` check, one-time ticket and
  HMAC attestation.
- **Durable-host token**: compared in constant time; never in argv, env or
  logs.
- **Script sandbox on the Electron engine**: a fresh `sandbox:true`,
  context-isolated, Node-free window; JSON-only crossing; a method allowlist.
- **Site modes**: enforced on request, navigation, redirect, window-open and
  service-worker paths.
- **Profile names**: match the spec regex and reject `..`. Electron refuses
  symlinked roots and tightens directories to 0700.
- **CDP mint and enrollment** use `--remote-debugging-pipe` on Unix;
  `DevToolsActivePort` is read only after a stale copy is removed.
- **Real-Chromium and setup-browser launches** refuse a debugging port.
- **Page collector**: keeps tokens in the page, stores parsed limit windows
  only, and scrubs its environment.
- **Linux sandbox**: hides `$XDG_RUNTIME_DIR` and blocks host loopback
  (`--disable-host-loopback`).

## Could not check

- Anything that needs a run. Examples: Electron 41's DevTools endpoint
  behaviour, whether `--no-sandbox` reaches every renderer, and whether the
  network log carries `Set-Cookie`.
- Windows: the sandbox's view of `%APPDATA%\agent-browser-profiles` and
  `%LOCALAPPDATA%\agent-harbor\browser-entities`, and its loopback reach.
- **Daemon cwd from inside a session**: HELD, fix pending. `<!-- 4b: neutralised -->`
- **The daemon's unauthenticated REST routes** reachable from an
  operator-instance page.
- **`extensions/gateway.rs`** beyond its header.
- **`automation-shell.ts`** (`sandbox:false`, `contextIsolation:false`,
  `webviewTag`) and which flows still use it.
- **Lima guest copy semantics** in `browser_guest.rs`.
