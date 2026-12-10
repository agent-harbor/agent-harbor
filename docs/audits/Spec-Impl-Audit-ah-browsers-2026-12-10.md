# Spec-vs-implementation audit: ah-browsers (Agent-Browsers and Browser-Automation), 2026-12-10

Cloud task `audit-ah-browsers`, part of the 2026-12-10 spec-versus-implementation audit.
This was a read-only audit: code reading, `rg`, `git log` and `git blame` only. Nothing was
built or run, so no test result is tied to a SHA. Every finding was checked against the code
by the lead auditor before filing.

## Revisions read

| Repository | Revision | What was read there |
|---|---|---|
| agent-harbor | `origin/agents` `e6e2e741a2737f44754b779569f06912d4ad78c5` | specs and code (cited `@e6e2e741a2`) |
| agent-harbor | `origin/agents` `644311274d6c106cc8c88139648c532a0325a203`, then `3f2dea326cbfd3d554757886b72cf00d32616b91` | re-fetched before filing and before committing; no cited path changed (`git diff --name-only e6e2e741a2 3f2dea326c`) |
| platform (submodule at agents) | `863cec96bb20846a939436a0b5968305581435d1` | searched for in-scope behaviour |
| platform `agents` tip | `10a869de5d13a220d8a85b9eb43a7bb81474e28d` | searched for in-scope behaviour |

The platform repository holds no implementation of anything in scope. At both revisions,
`rg -i 'browser.?profile|ah browser|site.?pack|captcha|siteModes'` matches only prose in
`contracts/` and `specs/`, so every in-scope statement is checked against agent-harbor.

Classes: IMPLEMENTED, DIFFERS, MISSING, UNSPECIFIED (ledger only), CONTRADICTS. In the tables
below, "planned" means text the spec marks planned, or work a milestone lists as not done; such
items are not counted as gaps.

## Summary per document

| Document | Statements checked | Impl. | DIFFERS | MISSING | UNSPEC. | CONTRA. | Filed |
|---|---|---|---|---|---|---|---|
| `specs/Agent-Browsers/Agent-Browser-Profiles.md` (1–554) | 72 | 52 | 13 | 1 | 4 | 2 | 3 |
| `specs/Browser-Automation/Browser-Command.md` 1–503 | 114 | 75 | 22 | 4 | 8 | 5 | 4 |
| `specs/Browser-Automation/Browser-Command.md` 504–1027 | 131 (+11 UNSPEC.) | 122 | 3 | 0 | 11 | 0 | 1 |
| `specs/Browser-Automation/Browser-Command.md` 1028–1818 | 119 | 96 | 8 | 1 | 12 | 2 | 2 |
| `specs/Browser-Automation/README.md` (1–549), `Codex.md` (1–49) and `Codex-Testing.md` (1–109), audited together | 98 | 62 | 7 | 15 (all listed as not done by a milestone) | 8 | 6 | 2 |

The README and the two Codex documents were audited as one span. Their counts were not recorded
per document. Of the 15 MISSING, the Codex automation (every statement of `Codex.md` and
`Codex-Testing.md` that describes it) is one block.

In the 504–1027 range, the 131 statements checked include 3 items listed as not done by a
milestone, 1 owner question and 2 statements not traced end to end. Its 11 UNSPECIFIED items are
counted outside the 131.

Totals: 534 statements checked, plus 11 UNSPECIFIED items counted outside them. 12 issues filed:
1 security, 1 waiting on an owner decision.
A DIFFERS or MISSING count includes items already recorded and items listed as not done by a
milestone; each is named in the per-document sections below.

## Issues filed

| Issue | Class | Severity | Spec |
|---|---|---|---|
| `issues/2026-12-10-a-vault-pull-replaces-a-browser-profiles-site-modes-and-a-site-modes-edit-is-never-pushed-security.org` | DIFFERS (security) | medium | Agent-Browser-Profiles.md:283-289 |
| `issues/2026-12-10-ah-browser-run-script-browser-fetch-resolves-without-the-response-body-in-the-electron-host.org` | DIFFERS | medium | Browser-Command.md:346-350 |
| `issues/2026-12-10-ah-browser-doctor-starts-a-second-electron-on-the-profile-of-a-live-durable-instance.org` | DIFFERS | medium | Browser-Command.md:111, :127, :216 |
| `issues/2026-12-10-ah-browser-click-and-type-dispatch-untrusted-synthetic-events-a-site-can-tell-apart.org` | DIFFERS | medium | Browser-Command.md:60-67, :359-361 |
| `issues/2026-12-10-a-killed-ah-browser-run-leaves-its-handoff-request-open-instead-of-retracted.org` | DIFFERS | medium | Browser-Command.md:532-535, :824-826 |
| `issues/2026-12-10-the-browser-automation-readme-requires-a-real-browser-for-every-providers-login-but-agent-browser-profiles-and-the-code-keep-chatgpt-claude-and-grok-in-electron.org` | CONTRADICTS (owner decision) | medium | README.md:121-125, :310-314, :509-513 vs Agent-Browser-Profiles.md:418-423 |
| `issues/2026-12-10-ah-browser-real-sites-sign-in-always-fails-for-a-site-configured-mode-agent.org` | DIFFERS | low-medium | Browser-Command.md:1092, :1101, :1161-1166 |
| `issues/2026-12-10-profile-choice-for-a-service-reads-a-cookie-store-the-automation-engine-does-not-use.org` | DIFFERS | low-medium | Agent-Browser-Profiles.md:38-46 |
| `issues/2026-12-10-ah-browser-service-uses-the-metadata-profilename-as-the-profile-path-instead-of-the-matched-directory.org` | DIFFERS | low-medium | Agent-Browser-Profiles.md:163 |
| `issues/2026-12-10-ah-browser-service-does-not-pre-navigate-to-the-services-entry-url.org` | DIFFERS | low-medium | Browser-Command.md:205 |
| `issues/2026-12-10-ah-browser-memory-cap-measures-the-electron-main-process-after-the-run-and-exits-1-not-137.org` | DIFFERS | low-medium | Browser-Command.md:1581-1584 |
| `issues/2026-12-10-ah-requesthumanattention-drops-attachments-without-an-error.org` | DIFFERS | low | README.md:408-418; Browser-Command.md:463 |

## De-duplication

Before filing, the issue store was searched at `origin/agents` `644311274d` and again at `3f2dea326c` and on every
`origin/audit/*` branch (`ah-top-4b-1210`, `ah-top-6a-1210`, `ah-top-6b-1210`). The searches were
`git grep -i -F` on each finding's symbols (`same_content`, `pageFetchScript`, `includeBody`,
`check_profile_canary`, `el.click`, `finalize_handoffs`, `personSignInSitePolicy`,
`sign_in_widened_site`, `EmbeddedOk`, `verify_profile_cookies`, `resolve_profile_seed`,
`service_entry_url`, `enforceMemoryGrowthCap`, `attachments`, …). The resolved history was
searched with `git log -i -S'<symbol>' -- issues/`. Also searched: `milestones/` (including
`milestones/2026-11-25-Spec-Review-Campaign*`), `*.status.md` and `docs/audits/`. None of the
filed findings is recorded elsewhere.

These findings were already recorded, so nothing was filed for them:

| Finding | Existing record |
|---|---|
| Scripts read `httpOnly` cookie values, `Set-Cookie` and credential headers (Browser-Command.md:1546-1560) | `issues/2026-12-05-ah-browser-scripts-read-httponly-cookie-values-and-set-cookie-headers-of-the-profile.org` (open) |
| Electron and Playwright automation tells in general (BRW-AREQ3) | `issues/2026-11-18-sites-detect-and-block-the-electron-automation-browser-under-playwright.org` (open; the synthetic-event case filed here is not named there) |
| A second `--new` race does not exit 75 | `issues/2026-11-05-a-browser-instance-new-that-loses-the-profile-race-fails-instead-of-exiting-75.org` (resolved) |
| `ah browser-profiles login` writes keyring (v11) cookies, not `--password-store=basic` (Agent-Browser-Profiles.md:477-481, :505-509) | `issues/2026-11-17-macos-has-no-supported-flow-to-sign-a-managed-browser-profile-in-to-google-so-the-voice-browser-can-use-the-session.org` (macOS-framed; the Linux variant should be added there) |
| Imported sessions are verified once, not per candidate; any account is accepted (Agent-Browser-Profiles.md:410-417, :441-447) | `issues/2026-11-30-login-acquisition-accepts-an-imported-session-for-any-account-of-the-provider.org`. To add: a candidate the server rejects is also left in the profile and blocks the rest. |
| Windows cookie import and decryption | `issues/2026-11-20-*` (four files) |

## Agent-Browser-Profiles.md

Read in full. Checked:
- base directory resolution per OS (`resolve_base_dir`, `lib.rs:560-600`);
- naming rules and the reserved `default`;
- profile choice for a service (`provider_discovery.rs`);
- directory layout;
- `capabilities.json` (`capability-cache.ts`, the Rust reader);
- `metadata.json` v1 and v2 fields, and the v1→v2 migration;
- the `siteModes` format and its rules (`site_modes.rs`, `site-modes.ts`, the 37 shared cases);
- environment variables;
- the login acquisition workflow (`login_acquisition/`);
- OSCrypt and `--password-store=basic` (`real-chromium.ts`, `browser-credentials-migration`).

Gaps:

| # | Class | Spec | Code | Outcome |
|---|---|---|---|---|
| N4 | DIFFERS | :283-289 siteModes changed only by Extensions | `vault_bridge.rs:1776-1781`, :2016-2031 | **filed (security)** |
| N7 | DIFFERS | :38-46 cookie-store ranking | `cookie_check.rs:259-267` vs `managed-session-store.ts:36-56` | **filed** |
| N1 | DIFFERS | :163 `profileName` not authoritative for path | `lib.rs:633`, :665; `browser.rs:3634` | **filed** |
| N2 | DIFFERS | :17-19 XDG fallback | `lib.rs:580-581` uses an empty or relative `XDG_DATA_HOME` as given; Electron falls back when it is empty and throws when it is relative (`automation-rpc.ts:7557-7563`) | over cap |
| N3 | DIFFERS | :381 `AGENT_BROWSER_PROFILE` is the default name | `browser_profiles/commands.rs:81,108,124` (`default_value="default"`); `browser.rs:1071,1094` (doctor) | over cap |
| N5 | DIFFERS | :217-220 `typing.target_wpm` | `lib.rs:233` `rename="targetWpm"`; the mouse struct stays snake_case | over cap |
| N6 | DIFFERS | :276-279 fingerprint "synthesized from the existing user-data-dir" | `lib.rs:488-495`, :685-700 use a fixed Linux Chrome/124 UTC value; milestone M10 chose this, so the spec wording is the stale side | over cap (spec fix) |
| N10 | DIFFERS | :414-417 import fails closed for device-bound sessions | import blockers are keyring / v11 / Full Disk Access only (`login_acquisition/import.rs:71-79`); `detect_migratability` is used only by sync and scan | over cap |
| N11 | DIFFERS | :94, :553-554 user-only permissions | `commands.rs:486` `create_dir_all`, `lib.rs:469` `fs::write` follow the umask (0755/0644) | over cap |
| N12 | DIFFERS | :524-526 `--decrypt` decrypts v10/basic values | `browser-credentials-migration/src/chromium.rs:234-238` strips 32 bytes from any plaintext of 32 bytes or more, with no host-hash or store-version check | over cap |
| N8 | DIFFERS | :505-509 password-store basic | `commands.rs:621-624` | existing record (see De-duplication) |
| N9 | DIFFERS | :410-417 per-candidate verification | `import.rs:110-124`; `mod.rs:551` | existing record |
| SC1 | DIFFERS | :532-549 partitioned-cookie identity | `chromium.rs:1131-1200` | planned: `milestones/Credential-Automation.milestones.org:1322` (M21) |
| SC2 | MISSING | :244-246 `humanCadenceDefaults` applied by `ah.type` / `ah.click` | no `ah.type` / `ah.click` | planned: `AH-Browser.milestones.org:747`, :792 (M7/M8) |
| N13 | CONTRADICTS | :284-289 "changes it in one case only" | Browser-Command.md:1129-1133, :1191-1193, :1355-1360 have the real-site suite write and restore its own profiles' `siteModes` | over cap (spec fix) |
| N14 | CONTRADICTS | :321-323 a pack's rule gets "the pack's declared default mode" | Extensions.md:1494, :1832 and `site_pack_rules.rs:90` use the stricter of the profile default and the pack's | over cap (spec fix) |

## Browser-Command.md, lines 1–503

Read in full: purpose, BRW-AREQ1–3 at the level of the code path, non-goals, instance
lifecycle, the durable host, subcommands, common flags, `doctor`, `run-script`, `screenshot`,
`dom`, `eval`, `network`, `instance`, and the `browser` and `ah` globals. Not traced:
- the refusal of non-serializable values by `eval --json` (:273);
- the in-session paths of `browser_session.rs`;
- Electron's `sessionOpen keepOpen` internals.

| # | Class | Spec | Code | Outcome |
|---|---|---|---|---|
| G1 | DIFFERS | :346-350 `fetch` returns `body` | `browser.rs:1202`, `page-fetch.ts:217-233` | **filed** |
| G8 | DIFFERS | :111, :127 one Electron per profile | `browser.rs:1087`, :1125, :4526-4553 | **filed** |
| G12 | DIFFERS | :60-67, :359-361 no tells; `click`/`type` options | `automation-rpc.ts:4102-4125` | **filed** |
| G4 | DIFFERS | :205 `--service` pre-navigates | `browser.rs:3626-3645`, :2455 | **filed** |
| G2 | DIFFERS | :233 "JavaScript or TypeScript file" | nothing transpiles; type annotations are an `EVAL_ERROR` | over cap |
| G3 | DIFFERS | :268 `dom --accessibility` uses `page.accessibility.snapshot()` | `automation-rpc.ts:6280-6316` `accessibilitySnapshotScript`, a heuristic over 7 tag kinds | over cap |
| G5 | DIFFERS | :223 doctor's service HEAD request comes "from inside the page context" | `browser.rs:4579-4613` uses reqwest from the CLI, without cookies or proxy and with a non-browser User-Agent | over cap |
| G6 | MISSING | :229 doctor exit 124 | doctor exits only 0 or 2 | over cap |
| G7 | DIFFERS | :222 canary `about:blank` → `data:` | only `about:blank` (`sessionOpen` refuses `data:`, commit 703dff024f) | over cap |
| G9 | MISSING | :284 `network --include-body` base64, 1 MiB cap, truncation | the Electron network log has no bodies, and `truncated:false` is hard-coded (`browser.rs:1769-1772`) | over cap |
| G10 | DIFFERS | :291 `cookies_count` | always 0 (`browser.rs:4221`) | over cap |
| G11 | DIFFERS | :447 `dialog` events | not teed in production; only the Playwright backend records them | over cap |
| G13 | DIFFERS | :60-67 locale and time zone plausible for the person | the profile `Fingerprint` is never applied by the Electron host | related to the 2026-11-18 record; over cap |
| G14 | DIFFERS | :211, :248 the default artifacts dir and the manifest are printed | not printed in human mode (`browser.rs:1259`, :2400-2404) | over cap |
| G15 | DIFFERS | :206-207 `--new` and `--instance` are mutually exclusive | `X` silently ignored | over cap |
| G16 | DIFFERS | :207 `--new` prints the ID to stderr | `doctor --new` prints none | over cap |
| G17 | DIFFERS | :210 errors still go to stderr with `--json` | errors go only to the envelope | over cap |
| G18 | DIFFERS | :321 the global's declared surface | `popups`, `evaluatePopup`, `waitForText` exposed but not declared | over cap (spec fix) |
| G19 | DIFFERS | :431-441 cookie shape `expires` / `sameSite` | raw Electron fields (`expirationDate`, `no_restriction`) | over cap |
| G20 | DIFFERS | :446 error `.cause` | never set (`automation-rpc.ts:5747`) | over cap |
| G21 | DIFFERS | :407-413 `screenshot type:'jpeg'`, `quality` | always PNG in production | over cap |
| G22 | DIFFERS | :304 banner `idle: 30m` | prints `1800s` | over cap (cosmetic) |
| M | MISSING ×2 | `--os` and the guest | ships (C4 below) | Status-line correction |
| C1 | CONTRADICTS | :102 resolution order (ancestor walk, then env var) | :206, Automation-Session-Lifecycle.md:20-25 and `browser.rs:4125-4157` put the env var first | over cap (spec fix) |
| C2 | CONTRADICTS | :198 "errors when no profile resolves" | :204 and the code default to `default` and create it | over cap (spec fix) |
| C3 | CONTRADICTS | :246, :250 the script shares the page's event loop | :1506 and the code run it in a sandboxed renderer | over cap (spec fix) |
| C4 | CONTRADICTS | :85, :1813 `--os` reserved for the future | `browser.rs:567-578`, `browser_guest.rs` ship it | Status-line correction |
| C5 | CONTRADICTS | :446 closed list of error codes | `NETWORK_REFUSED`, `FILE_INPUT_REFUSED`, `INVALID_ARGUMENT` used elsewhere in the spec and code | over cap (spec fix) |

## Browser-Command.md, lines 504–1027

Read in full: Handing the page to a person and Solving a captcha. Read but not traced end to end:
- the scheme and WebRTC clause (:710-714, deferred to § Site modes);
- the direct-launch rule (:575-577; only the daemon side);
- the egress classes for refused addresses;
- the 17-row threat-model table, checked only where it adds to the bullets.

| # | Class | Spec | Code | Outcome |
|---|---|---|---|---|
| D1 | DIFFERS | :532-535, :824-826 a killed run retracts | `browser_handoff.rs:994`; no signal handling for a per-command run | **filed** |
| D2 | DIFFERS | :825-829 responder `ui:<digest>` | the remote-view press records `remote_view` (`browser_handoff.rs:1089-1104`) | over cap (spec fix) |
| D3 | DIFFERS | :1018 solution "at most 64 KiB" | `browser_captcha.rs:60`, :226 count characters, not bytes | over cap |
| — | planned | :695-704 local-address exception (exact host, no `source`) | `allowsLocal` matches subdomains and ignores `source` (`automation-rpc.ts:1287-1292`) | planned: `milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org:541` (AQ6). Security-relevant: needs a Status line |
| — | planned | :929, :997-1001 overcharge rule, `provider_suspended` | absent | planned: same milestone :3394 (AQ12, `:status: planned`) |
| — | planned | step 5 caps | — | already marked "☐ Planned: AQ12" |

## Browser-Command.md, lines 1028–1818

Read in full:
- the real-site suite, including its config keys, defaults, refusals, exit codes, report,
  captures, sign-in, pack health checks and schedule;
- profile resolution;
- the output schema;
- sandboxing and safety;
- site modes;
- site packs;
- integration;
- open questions.

Partly read:
- `side-channels.ts` and `egress-proxy.ts`: constants only;
- token revocation in `browser_handoff.rs`;
- the gate internals in `browser_site_pack.rs`;
- the bundled `ebay` pack.

| # | Class | Spec | Code | Outcome |
|---|---|---|---|---|
| G1 | DIFFERS | :1092, :1161-1166 sign-in for any console | `browser_real_sites.rs:1982`, `site-modes.ts:427-441` | **filed** |
| G4 | DIFFERS | :1584 256 MiB, exit 137 | `automation-rpc.ts:6153-6161`, `browser.rs:2410-2414` | **filed** |
| G2 | DIFFERS | :1301-1306, :1388-1390 an empty-body 4xx/5xx is `error`/`http_<status>`; a pack's 404 or 410 is `broken` | `browser_real_sites_flow.js:126-134` gives `block`/`http_error_page`; `browser_real_sites.rs:1349-1358` | over cap (rests on Chromium's error-page behaviour) |
| G3 | DIFFERS | :1464-1501 one common envelope | `doctor` prints a bare `BrowserDoctorReport` with `message`; `instance new` prints a bare entity; `eval` `kind` is always `json`; `dom` `path` only with `--output` | over cap (likely a spec fix) |
| G5 | MISSING | :1501 `--force` overwrites `--output` | no `--force` flag (`browser.rs:3139-3152`) | over cap |
| G6 | DIFFERS | :1793-1795 a guest refuses a pack with `SITE_MODE_REFUSED`/`engine-cannot-enforce` | plain-text bail at `browser.rs:1166-1173` | over cap |
| G7 | DIFFERS | :1454-1456 metadata must exist; `browsers/chromium` is created on first use | inverted (`browser.rs:3809-3819`, :3891) | over cap |
| G8 | DIFFERS | :1804 `adapters/<service>/usage.ts` | `browser_usage_runtime.js` for 5 services | over cap (spec fix) |
| — | DIFFERS | :1546-1552 httpOnly values | — | existing record (2026-12-05) |
| C1 | CONTRADICTS | :1585 "a single open page; no multi-tab" | :1522, :1633, :1647-1654, :1776 allow and gate popups | over cap (owner question) |
| C2 | CONTRADICTS | :1464 one envelope for all subcommands | :1335, :1251, :1443 give section-specific shapes | over cap (spec fix) |
| — | CONTRADICTS | the synopsis at :190 omits `--capture-dir`, `schedule` and `sign-in` | :1038-1041 lists them | over cap (spec fix) |

## README.md

Read in full. Not read: the internals of `ah-automation-sessions`. The VNC rows for Windows and
macOS describe the platforms only.

| # | Class | Spec | Code | Outcome |
|---|---|---|---|---|
| D1 / C2 | CONTRADICTS | :121-125, :310-314, :509-513 | `login_acquisition/mod.rs:768-782`, `login_session_cmd.rs:102-109` | **filed (owner decision)** |
| D6 | DIFFERS | :408-418 `attachments` | `automation-rpc.ts:3690-3703` | **filed** |
| D2 | DIFFERS | :187 supported Chromium major range `130-133` | `adapters/runtime.ts:33-41` accepts `130-146` (Electron 41) | over cap (stale spec value; Status-line correction) |
| D3 | CONTRADICTS | :304-306: the re-auth bridge uses `BrowserLauncher` | `scripts/browser-launcher.ts:65-95` launches Playwright's own Chromium from `PLAYWRIGHT_CHROMIUM_EXECUTABLE` (dev shell only), not the detected installed browser that :121-125 require | over cap |
| D4 | DIFFERS | :124-125, :137-141 use the detection module | `browser_profiles/commands.rs:678-699` `find_chromium_binary` uses a fixed list and falls back to the literal `google-chrome` | over cap |
| D5 | DIFFERS | :140-141, :190-192 diagnostics name the acquired browser | `automation-rpc.ts:4794`, :5304-5309 always report Electron's `process.versions`, even on the real-Chromium engine | over cap |
| D7 | DIFFERS | :331-332 `target_wpm` is keystrokes per minute; :392-394 cool-down proportional to density | `typing.rs:146-149` uses words of 5 characters; `pacing.rs:40-43`, :80-88 make the cool-down inversely proportional | over cap (spec wording) |
| U5 | DIFFERS | :200-204 the version overrides are "for verification only" | `runtime.ts:78-84` honours them in production | ledger only |
| M1 | MISSING | :318-400 `ah.type`, `ah.click`, `ah.hover`, `ah.drag`, `ah.pacing.*` | not exposed | planned: `AH-Browser.milestones.org` M8 :789, M9 :837. M7 :744 is ticked although its text says "deferred". Status-line correction |
| M2 | MISSING | :531-548 `providerAccountId`, `accountEmail`, `accountIdCheck` | absent from `SubmitResearchBriefResponse` (`automation-rpc.ts:970-993`) | planned: `milestones/2026-11-23-Hub-Synced-Session-Search.milestones.org:619-667` (HSS6). Status-line correction |
| M4 | MISSING | :214-221 isolated agent sessions on Windows and macOS | `display_session.rs:53` says "(future)" | Status-line correction |
| C1 | CONTRADICTS | :20-22 a missing login is surfaced via the CDP screencast | :250-258 say login never uses the screencast | over cap (spec fix) |
| C3 | CONTRADICTS | :63-66 never automate the user's own browser | :45-52, and `ah ask --browser` does | over cap (spec fix) |

## Codex.md and Codex-Testing.md

Read in full. The Codex WebUI automation does not exist at the tip:
- `ah task` refuses cloud agents "for this release" (`task.rs:2641-2662`, :3026-3033);
- `cloud-providers/src/codex.rs` sets only a start URL;
- the cloud worker's driver `resources/cloud-automation/playwright-driver.js`
  (`cloud-automation-core/src/lib.rs:242-249`) has never existed.

This is listed as not done in `milestones/Cloud-Automation.status.md:272` (M2.C1 pending) and
`milestones/Cloud-Providers/Codex.status.md` ("Not yet started"). It is not filed. Both
documents need a "planned" Status line.

| # | Class | Statement | Outcome |
|---|---|---|---|
| C4 | CONTRADICTS | Codex-Testing.md:21, :56, :73 show the window on login failure, drift or captcha, against Codex.md:33-36 and Codex-Testing.md:32, :47, :85 (it stays hidden and a login request is raised) | over cap (spec fix) |
| C5 | CONTRADICTS | Codex.md:40 cites `docs/cli-spec.md` and `docs/configuration.md`, which do not exist; Codex-Testing.md:11 says `meta.json`, but the file is `metadata.json` | over cap (stale references) |
| C6 | CONTRADICTS | Codex.md:5 supports `cloud-codex`, but specs/CLI/task.md disables cloud agents for this release | out of scope (ah-cli) |

## Status-line corrections

- Browser-Command.md:85 and :1813 call `--os` reserved for the future, but it ships. The synopsis
  also omits `--os`, `--label` and `--viewport-size`.
- Browser-Command.md:695-704: the local-address exception for exact hosts only needs
  "☐ Planned: AQ6" (security-relevant, see above).
- Browser-Command.md:929 and :997-1001: the overcharge rule and `provider_suspended` need
  "☐ Planned: AQ12".
- README.md:187: the range 130-133 is stale (the code accepts 130-146).
- README.md:318-400: the human-like primitives need a "planned" marker (M7–M9). Also,
  `AH-Browser.milestones.org:744` is ticked although its text says "deferred".
- README.md:531-548: the three account fields of `submitResearchBrief` need "planned (HSS6)".
- README.md:214-221: isolated agent sessions on Windows and macOS are future work.
- Codex.md and Codex-Testing.md as a whole are not built (M2.C1).
- Agent-Browser-Profiles.md:532-549: the partitioned-cookie identity is M21, not done.
- Agent-Browser-Profiles.md:244-246: `humanCadenceDefaults` is never applied (M7/M8).
- Agent-Browser-Profiles.md:238-243: `fingerprint` "set on first use": no writer sets it and
  nothing reads it.
- `AH-Browser.milestones.org:186`: the `.ah-browser.lock` item is unchecked but is implemented
  (`browser_profile_lock.rs`). Line 302 still says "window-open denial", but popups are allowed
  and gated.

## Unspecified behaviour noticed (ledger only)

- `ah credentials reauth <grok-account> --method web` maps to `--service grok`
  (`web_reauth.rs:56-61`), but `scripts/provider-reauth-browser.ts:18`, :45-48 accept only
  chatgpt, claude, cursor and gemini. The wrapper exits 1 into `browser.log`, and the reauth waits
  until it times out. The README's mapping table does not list Grok.
- The legacy `AutomationShell` puts every profile in one shared partition
  (`automation-shell.ts:142`). Only test-harness code uses it.
- `requestHumanAttention`:
  - `expect_response` defaults to false;
  - `urgency` defaults to high;
  - `expires_in_secs` is capped at 7 days;
  - a handoff without `expires_in_secs` times out after 300 s (`router.rs:155`) whatever
    `--timeout` says;
  - `title` and `body` have length limits.
- The pacing presets' numeric values (typing, mouse, density), which no spec states. They are
  listed in full in the audit notes.
- `browser.click` and `browser.type` ignore their options (folded into the synthetic-event issue).
- A weston fallback compositor exists (`automation_host.rs:250`); the spec mentions only sway.
- Pack check ids can collide: `pack_check_id` (`browser_site_pack_health.rs:212-229`) folds
  non-alphanumerics, so `foo-bar/x` and `foo/bar-x` share an id, a profile and a report.
- Site ids may be at most 40 characters and may not start with `-`.
- Sign-in has a minimum timeout of 60 s.
- Pacing values are capped at 600 000 ms.
- `--every` accepts `min`.
- `schedule remove` is not refused under CI.
- The site-mode refusal text says "(GET, HEAD)", though OPTIONS and TRACE are also allowed.
- Reason tokens the spec's tables do not list: `step_timeout`, `navigation_failed`, `flow_failed`,
  `run_failed`, `killed`, `no_envelope`, `spawn_failed`, `capture_dir_failed`, `no_instance`,
  `pack_invalid`, `disabled`, `http_error_page`. Captcha reasons it does not list:
  `solver_unavailable`, `invalid_request`.
- `--idle-timeout` maximum 24 h.
- Output files are never overwritten.
- A single-colour PNG after `--wait-for` is an `ARTIFACT_INVALID`.
- `goto` always reports status 200.
- `waitFor` defaults to `attached`.
- Artifacts are capped at 5 MiB per run.
- doctor `--timeout` has no minimum.
- `--instance` naming a profile other than `--profile`'s silently wins.
- Metadata rewrites drop unknown keys inside `loginExpectations` entries.
- `capability-cache.ts` overwrites a file with an unknown `schemaVersion` as v1.
- `scripts/agent-browser-profiles.ts` accepts a relative base directory and does not validate names.
- `ah ask` gives `AGENT_RESEARCH_PROFILE` precedence over `AGENT_BROWSER_PROFILE`.
- Undocumented top-level metadata keys: `providerEmails`, `email`, `realSitesSignInPending`.
- `browserFamily` can be `safari`.

## Questions for the owner

1. Do ChatGPT, Claude and Grok log in through Electron or a real Chromium? (filed issue)
2. Should `siteModes` travel through the vault at all, or stay per device and survive a pull?
   (security issue)
3. Should the test backends (`AH_BROWSER_SCRIPT_BACKEND`) match production? Most e2e tests use
   them, and `fetch` body, `dialog` events, real click/fill and JPEG screenshots differ only in
   production.
4. Browser-Command.md:1585 "a single open page" against the popup gating at :1633-1654: which
   holds?
5. Browser-Command.md:799-802 multi-tenant `HANDOFF_UNAVAILABLE` cannot occur, because a
   multi-tenant server runs no browser hosts. Should the sentence say that?
6. BRW-AREQ1 says the suite "runs on a schedule", but the schedule is opt-in. Is that enough?
7. Should the re-auth bridge (`--method web`) move from `BrowserLauncher` to
   `launchRealChromiumContext`, and should it cover Grok?
8. Must application-specific keys inside `loginExpectations` entries survive Agent Harbor's
   rewrites?
9. Two concurrent commands on one per-command instance each start an Electron on the same
   profile. Is that intended?

## Extra gaps over the cap

Every row above marked "over cap" is a candidate. The strongest ones, in order:
1. The local-address exception (AQ6), once the milestone lands.
2. N3: `AGENT_BROWSER_PROFILE` is ignored by `ah browser-profiles` and `doctor`.
3. G9: `network --include-body` records no bodies.
4. G3: `dom --accessibility` is a heuristic, not an accessibility snapshot.
5. N10: device-bound sessions are imported.
6. N2: an empty `XDG_DATA_HOME` puts profiles under the current directory.
7. N11: profile files are not user-only.
8. G5 (1–503): doctor's service probe runs outside the page.
9. G2 (1028+): an empty-body 4xx is reported as a block.
10. D3/D4: the re-auth and login browsers do not come from the detection module.
11. D5: version diagnostics name Electron on the real-Chromium engine.
12. G2: TypeScript scripts are not transpiled.

## Out of scope candidates

| Candidate | Owning group |
|---|---|
| `ah inbox list --kind browser_handoff` flags | ah-cli (`specs/CLI/inbox.md`) |
| Codex `cloud-codex` vs disabled cloud agents | ah-cli (`specs/CLI/task.md:517`) |
| `ah desktop login-session` Electron routing (CLI/desktop.md:244-249) | ah-cli |
| `[captcha-solver]` configuration keys | ah-top (`specs/Configuration.md`) |
| Person-credential and daemon-auth rules | ah-top (`specs/Sensitive-Data-Sources.md`) |
| Automation-Session-Lifecycle.md:230 `--verbose` ID on auto-create | ah-top |
| Interactive-Login-Requests.md § Credential carry (backs the README side of the login issue) | ah-top |
| `ah desktop` has no `ah.requestHumanAttention` (Computer-Use.md:1061; tracked `Computer-Use.milestones.org:5363`) | Computer-Use |
| macOS sandbox no-network allowance | Sandboxing |
| Site-pack format and gate (Extensions.md) | ah-top |
