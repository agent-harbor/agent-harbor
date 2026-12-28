<!-- cspell:words userdatadir runscript devtools dompath xpath cdp turnstile webdriver navigator pageerror permissionrequest screencast Cloudflare TEMPFAIL microdata preorder backorder minimised -->

## `ah browser` — Profile-Bound Browser Scripting CLI

### Purpose

`ah browser` is a top-level CLI that drives an **Agent Browser Profile** (see [Agent-Browser-Profiles](../Agent-Browsers/Agent-Browser-Profiles.md)) for ad-hoc and scripted interactions with web sites the user is already authenticated to. It is the browser-side counterpart of [`ah desktop`](../Computer-Use/Computer-Use.md#cli-interface): both commands accept JavaScript/TypeScript automation scripts and emit structured output, but where `ah desktop` drives native GUIs through Appium, `ah browser` drives a profile-bound Chromium (Playwright) instance hosted by Electron.

The command serves three audiences:

1. **Developers and operators** exploring authenticated web surfaces (e.g. reading the Claude or Gemini usage page) without writing one-off scripts each time.
2. **Service integrations** that need a deterministic, file-based hook to scrape an authenticated page (e.g. the [usage-limit collector](../Credentials-Management.md#known-gaps) that feeds `HealthTelemetry::rate_limits`).
3. **AI agents** that need to execute small, well-scoped browser actions during a coding task without the heavyweight footprint of the existing `ah ask` Electron-RPC flow.

### Relationship to existing commands

- [`ah browser-profiles`](../CLI.md#ah-browser-profiles) manages the **lifecycle** of profiles (create, delete, list, login, import cookies). It does not drive a profile. `ah browser` does the opposite: it expects a profile to already exist and drives it.
- [`ah ask`](Codex.md) and the other per-service automations described in this folder (`Codex.md`, future `ChatGPT.md`, `Claude.md`, `Gemini.md`, `Grok.md`) are **production integrations**. They expose narrow, hard-coded behaviors ("submit a research brief", "submit a Codex task") and they own their own DOM selectors. `ah browser` is the **general-purpose** surface those integrations could be prototyped against; it does not replace them.
- [`ah desktop`](../Computer-Use/Computer-Use.md#cli-interface) drives native GUIs. The two commands share script-execution conventions (file or stdin, JSON output, artifact manifest) but address disjoint targets. They can be combined in a single agent workflow.

### Authoritative requirements (BRW-AREQ1–BRW-AREQ3)

Stated by the operator on 2026-11-12. The motivating case: an agent that
acquires compute for an organization watches dealer web shops, classifieds and
a hosting provider's server auction and console, opens each listing's own
page, captures it and checks it is current, through a browser profile that
belongs to the organization. None of this has been tried against real sites:
every test of `ah browser` so far runs against fixtures or stubbed challenge
pages ([Codex-Testing.md](Codex-Testing.md)).

#### BRW-AREQ1: `ah browser` is validated against real commercial sites `[status:approved]`

A real-site suite runs `ah browser` with a persistent profile and human pacing
against named live sites of each class the use case needs (dealer web shops,
classifieds, a hosting provider's console and auction pages), through read-only
flows: search, open a listing, capture it, read its price and availability. It
runs on a schedule and reports, per site, whether the flow passed, met a
challenge or was blocked. A site that starts blocking is reported, not retried
harder.

The sites the suite covers and their read-only flows come from the installed
site packs' health checks ([Extensions.md → Site packs](../Extensions.md#site-packs-site-areq1site-areq6)),
plus any sites in the user's own suite configuration.

#### BRW-AREQ2: A challenge hands the page to the person, and the handoff is measured `[status:approved]`

When a site shows a captcha, a login wall or a bot check, the agent stops and
raises an inbox request that opens the live page for the person through remote
view ([README § User Intervention — Remote Display](README.md#user-intervention--remote-display));
the agent resumes on the same page once the person is done. Agent Harbor
records, per site and per handoff, the time from the challenge to the person
taking over, the person's minutes on it, and whether the flow then completed,
so the cost of a browser path in the person's time is known.

#### BRW-AREQ3: Look like one consistent person; captchas go to a granted solver or to the person; each site has a mode `[status:approved]`

Decided by the operator on 2026-11-12, amended on 2026-11-18 by Zahary
Karadjov to state the browser policy he decided on 2026-11-16: our browsers
are indistinguishable from a regular end-user browser, so upstream providers
have no basis on which to block our functionality. Agent Harbor therefore
removes every automation tell a site can observe, including the ones that
reveal Electron or Playwright as the host, and keeps each profile's
fingerprint, locale, time zone and pacing stable and plausible for the
person or company it belongs to. It presents one consistent person per
profile: it does not rotate fingerprints between sessions, and it does not
invent a fingerprint that differs from the real browser engine it runs. A
site that still tells our browser apart from a regular end-user browser is
a defect to fix, not an accepted limitation. A captcha is
solved by a **captcha-solver provider** only when the session holds the
captcha capability
([Interactive-Login-Requests.md APR-AREQ4](../Interactive-Login-Requests.md#apr-areq4-the-operator-grants-a-session-capabilities-within-limits-at-two-layers-statusapproved)):
providers are pluggable, each with a monthly spend cap, and every use is
audited; none is configured by default. Otherwise the person solves it
(BRW-AREQ2). Each site has a mode the operator sets in the profile's
configuration: `agent` (full use within the session's capabilities),
`read-only`, or `operator-only` (agents only read alert mail about it). A site
whose terms forbid agents should be set `operator-only`.

### Non-Goals (v1)

- No process-survival across reboots. Idle-bounded instances (see [Instance Lifecycle](#instance-lifecycle)) live only for the duration of the user's login session and are reaped after 30 min of inactivity. Long-lived session machinery that survives reboots remains a v2 concern.
- No multi-tab automation inside a single instance. v1 binds one open page per instance; spawn a second instance against a different profile if you need parallelism.
- No video recording. Use `ah desktop` or the per-service automations when recording is required.
- No OCR or screenshot diffing. Screenshots are produced verbatim.
- No cross-executor dispatch. v1 runs on the local machine only; `--executor`/`--os` flags are reserved for future expansion to keep the surface aligned with `ah desktop`.
- No headless browsing. A browser that a site can see is always a full,
  headed browser engine (its window may be minimised or offscreen); BRW-AREQ3
  requires it to be indistinguishable from a regular end-user browser.

### Why Electron, not standalone Playwright

This is the same constraint that governs the rest of this spec folder — see [README › Why Electron](README.md#why-electron-not-standalone-playwrightchromium). Standalone Playwright/Chromium is reliably detected and blocked by Cloudflare Turnstile and the bot-detection used by Claude, ChatGPT, Gemini, and Grok. Electron embeds a stock Chromium engine, presents as a regular desktop application, and does not trip `navigator.webdriver` heuristics. Where a site can still detect the Electron host or the Playwright driver, BRW-AREQ3 makes that a defect: the host must hide it. `ah browser` therefore runs Playwright **inside** an Electron host process spawned by the CLI, not as a standalone Playwright client.

Concretely, the CLI spawns the same Electron binary that powers `ah ask`. The Electron host registers a small set of JSON-RPC methods (extending the existing `automation-rpc.ts` surface) that:

- Open a Playwright `BrowserContext` against the profile's `<profile>/browsers/chromium` directory using `session.fromPath(...)`-backed `BrowserWindow`s (see [README › Electron Profile Model](README.md#electron-profile-model)).
- Inject the `browser` global into a sandboxed script context, evaluate the user's TypeScript/JavaScript code, and stream artifacts back over the RPC channel.
- Keep the page open between scripts for a durable instance, or close the context and exit when the script returns or throws for a per-command one ([Instance Lifecycle](#the-durable-host-and-its-page)).

### Instance Lifecycle

`ah browser` manages **instances** — long-lived Electron child processes, each bound to one Agent Browser Profile. The default-resolution algorithm (process-tree ancestor walk → env var → unique-alive fallback → auto-create), the `attach` handoff, the `AH_BROWSER_INSTANCE` env var, the `--start-shell` flow, the 30-minute idle reaper, and the on-disk discovery format are defined once in [Automation-Session-Lifecycle](../Automation-Session-Lifecycle.md). `ah browser` is a direct consumer of that mechanism with the following bindings:

| Aspect             | Binding for `ah browser`                                                                                                                                                                                                                                                                           |
| ------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Entity noun        | **instance**                                                                                                                                                                                                                                                                                       |
| Targeting flag     | `--instance ID\|NAME`                                                                                                                                                                                                                                                                              |
| Fresh-spawn flag   | `--new`                                                                                                                                                                                                                                                                                            |
| Env var            | `AH_BROWSER_INSTANCE`                                                                                                                                                                                                                                                                              |
| Discovery dir      | `<runtime-dir>/agent-harbor/browser-entities/`                                                                                                                                                                                                                                                     |
| Concurrency rule   | **One alive instance per profile.** Chromium does not allow two processes to share a user-data-dir, so the `--new` path acquires `<profile-root>/.ah-browser.lock`. A second `--new` for the same profile fails with `EX_TEMPFAIL` (exit 75); a `--new` for a different profile runs concurrently. |
| Cost-to-create     | A few seconds of Electron startup.                                                                                                                                                                                                                                                                 |
| Cost-to-keep-alive | 200–400 MiB per Chromium tab.                                                                                                                                                                                                                                                                      |
| Idle default       | 30 min (aggressive on purpose; instances are cheap to recreate).                                                                                                                                                                                                                                   |

Compared to `ah desktop` sessions, browser instances are cheap to recreate and memory-hungry to retain, so the default reaper aggressively garbage-collects untouched instances. Long agent runs override with `--idle-timeout 0` at `instance new` time.

The remainder of this section describes only the browser-specific surface; see the shared spec for everything else (resolution order, `attach` semantics, `--start-shell`, etc.).

#### The durable host and its page

An instance created **explicitly** — `ah browser instance new`, or `--new` on a per-page command — is served by a durable host: the hidden `ah browser internal-host --durable` process launches the Electron automation host, opens **one page** (`sessionOpen` with `keepOpen: true`, so the page is not closed on the session timeout), and keeps both for the instance's lifetime. `instance new` returns only once that page is open, so the next command, or the person in front of a `--headed` window, finds it there.

- **Commands act on the instance's page.** `run-script`, `screenshot`, `dom`, `eval` and `network` targeting the instance (by `--instance`, `AH_BROWSER_INSTANCE`, `attach`, or default resolution) send their script to the host, which runs it with `sessionEvalScript` on the page it keeps. Navigation, cookies, form state and anything a person did in the window carry over from one command to the next. `--url` is optional for the convenience commands: given, the command navigates first, as before; omitted, it acts on the current page without navigating. Without `--url` a command needs a durable instance; otherwise it fails before starting anything and says to pass `--url` or create one.
- **Visibility is decided at spawn.** `--headed` shows the window on the operator's desktop (on Linux, on the display the host was started with). A per-page command that passes `--headed` for an instance created without it fails. The viewport is fixed at creation too (`instance new --viewport-size WxH`); a different `--viewport-size` on a later command is ignored with a warning.
- **Transport.** The host listens on a loopback TCP port and publishes the port and a random 256-bit token in `<runtime-dir>/agent-harbor/browser-entities/<id>.host` (owner-only, mode 0600) next to the registration, whose `rpc_endpoint` is `ah-browser-host://<profile-root>?headed=<bool>`. One JSON line each way per command; commands are served one at a time, in arrival order. A script's `ah.requestHumanAttention` works as in a per-command run ([Handing the page to a person](#handing-the-page-to-a-person)): the command's request says it answers the host's own requests (`host_calls`), and the host then keeps that connection open both ways, forwarding each of the Electron host's requests and notifications to the command as a `{"host_call": …}` line and relaying the command's `{"host_reply": …}` answers back. The `ah browser` that sent the script raises the inbox request, pauses the reaper (as the pause's holder), records the measurements and withdraws an unfinished request at the end of its run; the host only relays. A command that goes away while a handoff is pending (killed, or past its `--timeout`) has the request rejected with `HANDOFF_CANCELLED`, which closes the view. An older host or an older `ah` on either side makes the call fail at once with `HANDOFF_UNAVAILABLE`. A command that cannot reach the host fails; it never starts a second Electron on the profile, which could not see the instance's page.
- **Site modes.** The host opens the page with the profile's site modes and refuses a command whose reading of the profile's modes differs (`PROFILE_NOT_READY`): changed modes apply to a new instance, never silently to an old one.
- **A window the person closed** is reopened (blank) on the next command, which gets a warning saying so.
- **Teardown.** `instance kill` (SIGTERM to the host), idle reaping, and removal of the registration make the host shut Electron down and delete its state file; a host that dies abruptly takes Electron with it, because the automation host exits when its stdin closes. If Electron exits, the host removes the registration and exits.
- **Older Electron hosts.** A host that does not confirm `keepOpen` (`keep_open: true` in the `sessionOpen` result) predates durable instances; `instance new` warns, and the instance falls back to the per-command behaviour below.

Implicit auto-creation (the last step of default resolution, when a command names no instance) still creates a keepalive-only instance, as does `doctor --new` and the test script backends (`AH_BROWSER_SCRIPT_BACKEND=local|playwright`): each command then starts its own Electron, navigates to `--url` (required there), and shuts it down, so a one-off command does not leave a browser running. Only the profile's cookies persist between such commands. `instance info`/`list` report which kind an instance is (`mode`: `durable` or `per-command`, and `headed`).

The motivating case is a sign-in handoff. The person signs in to a site in a visible window, including password and second factor; an agent then fills a form on the same page:

```bash
ah browser instance new --profile acme-dev --name enroll --headed --idle-timeout 0
ah browser eval --instance enroll --url https://developer.example.com/enroll --js 'document.title'
# … the person signs in in the window …
ah browser eval --instance enroll --js 'location.href'          # the page the person left
ah browser run-script --instance enroll ./fill-form.js            # acts on that page
ah browser instance kill enroll
```

### Subcommands

`ah browser` exposes a small command surface around the instance lifecycle described above. Six **per-page commands** drive an instance: a diagnostic command (`doctor`), an open-ended scripting command (`run-script`), and four convenience wrappers (`screenshot`, `dom`, `eval`, `network`) that are syntactic sugar over `run-script` with a pre-packaged script. One **`instance` sub-group** manages instance lifetime explicitly.

```
ah browser doctor       [--profile NAME] [--instance ID|NAME] [--new] [--json]
ah browser run-script   [SCRIPT_PATH] [--profile NAME] [--service SVC]
                        [--instance ID|NAME] [--new]
                        [--output-dir DIR] [--headed] [--timeout SECS]
                        [--json]
ah browser run-script   --pack PACK SCRIPT [--profile NAME]
                        [--instance ID|NAME] [--new]
                        [--output-dir DIR] [--headed] [--timeout SECS]
                        [--json]
ah browser screenshot   [--profile NAME] [--instance ID|NAME] [--new]
                        [--url URL] --output FILE
                        [--service SVC] [--headed] [--full-page]
                        [--wait-for SELECTOR] [--timeout SECS]
ah browser dom          [--profile NAME] [--instance ID|NAME] [--new]
                        [--url URL]
                        [--service SVC] [--headed] [--accessibility | --html]
                        [--selector SELECTOR] [--wait-for SELECTOR]
                        [--timeout SECS] [--output FILE]
ah browser eval         [--profile NAME] [--instance ID|NAME] [--new]
                        [--url URL] --js EXPR
                        [--service SVC] [--headed] [--wait-for SELECTOR]
                        [--timeout SECS] [--json]
ah browser network      [--profile NAME] [--instance ID|NAME] [--new]
                        [--url URL]
                        [--service SVC] [--headed] [--filter REGEX] [--include-body]
                        [--duration SECS] [--timeout SECS]
                        [--output FILE]

ah browser instance new      --profile NAME [--name NAME] [--idle-timeout SECS]
                             [--start-shell] [--headed] [--viewport-size WxH] [--json]
ah browser instance list     [--profile NAME] [--json]
ah browser instance info     <ID|NAME> [--json]
ah browser instance attach   <ID|NAME>
ah browser instance shell    <ID|NAME>
ah browser instance kill     <ID|NAME>... | --all

ah browser handoffs list     [--site HOST] [--since TIME] [--limit N] [--json]
ah browser handoffs export   [--format json|csv] [--site HOST] [--since TIME]
                             [--limit N] [--output FILE]

ah browser real-sites        [--site ID]... [--pack EXTENSION/PACK]... [--output-dir DIR] [--json]
```

`handoffs` reads the measurements of past handoffs back (see
[Handing the page to a person](#handing-the-page-to-a-person)); it drives no
instance. `real-sites` runs the live real-site suite over the operator's
site list ([The real-site suite](#the-real-site-suite)).

Either `--profile` or `--instance` must resolve to a profile binding; `--service` is treated as a `--profile` shortcut for resolution. The CLI errors out before spawning Electron when neither is available.

#### Common flags

| Flag                                       | Description                                                                                                                                                                                                                                                                                                                                                                                           |
| ------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--profile <NAME>`                         | Profile name as resolved by [Agent-Browser-Profiles](../Agent-Browsers/Agent-Browser-Profiles.md). Used when resolving or creating an instance; ignored if `--instance` selects a live instance whose bound profile already matches. Defaults to `default` for `doctor`/`run-script`; effectively required for the convenience subcommands so URLs are unambiguous.                                   |
| `--service <SVC>`                          | Optional shortcut. Accepted values match the per-service automations in this folder (`claude`, `chatgpt`, `gemini`, `grok`, `codex`, ...). When set, the CLI resolves a profile that owns the canonical host for that service, pre-navigates to its entry URL, and uses the service's preferred wait condition. Fully overridden by an explicit `--url`.                                              |
| `--instance <ID\|NAME>`                    | Target an existing alive instance. Errors with exit 69 if the instance does not exist or was reaped. Mutually exclusive with `--new`. When neither flag is given, default resolution runs as documented in [Automation-Session-Lifecycle § Default-resolution algorithm](../Automation-Session-Lifecycle.md#default-resolution-algorithm) (env-var → process-tree walk → unique-alive → auto-create). |
| `--new`                                    | Spawn a fresh instance for this command. Its ID is printed to stderr before the command runs (and is included in `--json` output). The instance survives for the idle window after the command completes. Errors with exit 75 if another alive instance already holds the profile lock. Mutually exclusive with `--instance`.                                                                         |
| `--headed`                                 | Show the Electron window. Default is hidden (`show: false`, matching the rest of the spec folder). When passed alongside `--instance` for an already-headless instance, the CLI errors — the window-visibility decision is made at spawn time.                                                                                                                                                        |
| `--timeout <SECS>`                         | Per-command wall-clock timeout. Default 60 s; minimum 5 s. Exceeding it terminates the RPC call but does **not** tear down the instance — only the command fails (exit 124); the instance remains alive and serves subsequent calls.                                                                                                                                                                  |
| `--json`                                   | Emit a machine-readable JSON report on stdout instead of human-readable text. Errors are still printed to stderr. See [Output Schema](#output-schema).                                                                                                                                                                                                                                                |
| `--output-dir <DIR>` (run-script only)     | Directory the script's artifacts are written into. Created if missing. Defaults to a fresh temp directory whose path is printed at the end of the run.                                                                                                                                                                                                                                                |
| `--output <FILE>` (screenshot/dom/network) | Destination file. Required for `screenshot`, optional for `dom` and `network`.                                                                                                                                                                                                                                                                                                                        |

#### `ah browser doctor`

A read-only health check. It must succeed before any other subcommand is expected to work and should be wired into [`ah health`](../CLI.md#ah-health) as a contributor.

Checks performed:

1. The Electron binary that backs browser automation can be located and launched.
2. The named profile exists, has a valid `metadata.json`, and its `browsers/chromium` directory is readable.
3. A short canary navigation (`about:blank` → `data:text/html,...`) succeeds inside the profile-bound context within the timeout.
4. The expected service entry URL is reachable, if `--service` was supplied (one HEAD request from inside the page context, no DOM assertions).

Exit codes:

- `0` — all checks pass.
- `2` — one or more checks failed (details on stderr or in the JSON report).
- `124` — overall timeout exceeded.

#### `ah browser run-script`

Runs a user-supplied JavaScript or TypeScript file (or stdin when `SCRIPT_PATH` is omitted) inside the Electron host with the `browser` global injected. Exit code is `0` when the script returns, `1` for uncaught errors inside the script, and `124` on timeout.

```bash
# From a file
ah browser run-script ./script.ts --profile claude --service claude

# From stdin
echo 'const tree = await browser.dom({ accessibility: true }); console.log(JSON.stringify(tree));' \
  | ah browser run-script --profile claude --service claude --json
```

Script execution follows the same lifecycle as [`ah desktop run-script`](../Computer-Use/Computer-Use.md#cli-interface):

1. The CLI generates a small wrapper that imports the host-side Playwright `Page` proxy and binds it to the `browser` global. The wrapper is prepended to the user's script.
2. The combined script is sent to the Electron host over RPC, evaluated, and its return value plus emitted artifacts are streamed back.
3. The CLI writes artifacts under `--output-dir` and prints a manifest.

The script does **not** run in the user's Node.js — it runs inside the Electron host, sharing the renderer's event loop with the page itself. Long-running synchronous code in the user script blocks the page, so scripts must `await`.

With `--pack PACK SCRIPT` the command runs the script named `SCRIPT` of the
installed or bundled site pack `PACK` (`<pack>` or `<extension>/<pack>`)
instead of a file, after the pack passed the trust gate, and confined to the
pack's declared domains ([Site packs](#site-packs)). `--service` and `--os`
cannot be combined with it.

`--url` on the convenience commands below is optional when the command targets a durable instance ([The durable host and its page](#the-durable-host-and-its-page)): omitted, the command acts on the instance's current page.

#### `ah browser screenshot`

Navigates the profile to `--url` (or stays on a durable instance's current page), optionally waits for `--wait-for`, takes a PNG screenshot, and writes it to `--output`. With `--full-page`, captures the entire scroll-extent rather than just the viewport.

#### `ah browser dom`

Dumps the DOM of `--url`. The two output flavors are mutually exclusive:

- `--accessibility` (default): the accessibility tree from `page.accessibility.snapshot()`. Mirrors the contract `ah desktop` exposes for native GUIs and is the recommended flavor for agent consumption (token-efficient, role-based).
- `--html`: the rendered outer HTML. Pass `--selector` to scope it to a sub-tree. Useful for one-off scraping where the accessibility tree is incomplete.

#### `ah browser eval`

Runs a single JavaScript expression in the page context and prints the result. The expression must be either an arbitrary expression or an `async () => ...` arrow function — the CLI auto-wraps a bare expression in `(async () => (<expr>))()`. A returned promise or any other thenable is awaited in the page's own realm, so pages whose `Promise` is replaced (Zone.js on Angular sites) return the settled value, never the promise object. With `--json`, the result is JSON-stringified (and the CLI errors if it is not JSON-serializable); without `--json`, the CLI prints the value once: a string as is, anything else as JSON.

```bash
ah browser eval --profile claude --service claude \
  --url 'https://claude.ai/settings/usage' \
  --js 'document.querySelector("[data-testid=usage-bar]").textContent' \
  --json
```

#### `ah browser network`

Navigates to `--url` and records HTTP traffic for `--duration` seconds (default 10, max 120) into a HAR-flavored JSON file. With `--filter REGEX`, only requests whose URL matches are kept. `--include-body` records request and response bodies as base64 (capped at 1 MiB per entry; oversized bodies are truncated and flagged). The output is a single JSON document; for very large captures, agent consumers should prefer scripting `run-script` with `browser.network()` instead.

#### `ah browser instance`

Explicit lifetime management for browser instances. The semantics of `new`, `list`, `info`, `attach`, `shell`, and `kill` — including stdout contracts, env-var integration, the `--start-shell` flow, and stale-entry reaping — are inherited verbatim from [Automation-Session-Lifecycle § Lifecycle subcommands](../Automation-Session-Lifecycle.md#vocabulary-across-commands). The browser-specific bits are:

- `instance new` requires `--profile <NAME>` (the instance is profile-bound for its lifetime). It starts the durable host and returns once the page is open. `--headed` toggles the Electron window visibility at spawn time and cannot be changed later.
- `instance info` adds browser-specific fields to the JSON record: `current_url` (asked of a durable instance's page; `about:blank` otherwise), `loaded_state` (`page-open` for a durable instance, `lifecycle-ready` otherwise), `cookies_count`, `mode` (`durable` or `per-command`) and `headed`. The base record format is defined in the shared spec.
- `instance kill` is symmetric with `rm -f`: already-reaped IDs return exit 0 with a warning. `--all` is required to kill everything at once.

Examples:

```bash
# Create + capture ID into the shell session env var (no AH_BROWSER_INSTANCE set yet)
export AH_BROWSER_INSTANCE=$(ah browser instance new --profile claude)
ah browser screenshot --url https://claude.ai/settings/usage --output usage.png
ah browser eval --js 'document.title' --json

# Or jump into a dedicated subshell with the env var pre-set
ah browser instance new --profile claude --name claude-usage --start-shell
# (subshell): Active ah browser instance: claude-usage (profile: claude, idle: 30m)
# (subshell): exit

# Hand the instance off to a second terminal
# terminal A:  ah browser instance new --profile claude --name nightly
# terminal B:  ah browser instance attach nightly
#              ah browser screenshot --url ...   # implicit target is now nightly

# Inspect / list / kill — same shape as the shared spec
ah browser instance info claude-usage --json
ah browser instance list --json
ah browser instance kill claude-usage
ah browser instance kill --all
```

### The injected `browser` global (for `run-script`)

The `browser` global is the only API surface available to user scripts in v1. It is a thin, deliberately small wrapper over Playwright's `Page` plus a few convenience methods. It is **not** the full Playwright API — extending it goes through this spec, not the implementation.

```ts
declare const browser: {
  /** Navigate the underlying page; resolves once `waitUntil` fires. */
  goto(url: string, opts?: GotoOptions): Promise<NavigationResult>;

  /** Accessibility snapshot or rendered HTML, scoped to the current page or a selector. */
  dom(opts?: DomOptions): Promise<AccessibilityNode | string>;

  /**
   * PNG screenshot. The returned `path` is relative to `--output-dir`; a
   * `name` without an extension gets `.png`.
   */
  screenshot(name: string, opts?: ScreenshotOptions): Promise<{ path: string }>;

  /**
   * Evaluate in the page context, like `page.evaluate()`. A thenable result is
   * awaited in the page's realm (Zone.js `ZoneAwarePromise` included).
   */
  evaluate<T = unknown>(
    jsExprOrFn: string | ((...args: unknown[]) => T),
    ...args: unknown[]
  ): Promise<T>;

  /** `fetch` from the page context, so cookies and same-origin policy match the loaded page. */
  fetch(
    url: string,
    init?: RequestInit,
  ): Promise<{ status: number; headers: Record<string, string>; body: string }>;

  /**
   * Snapshot of network activity since the last `clearNetwork()` (or page
   * load). Credential headers are withheld (see "What the methods still give").
   */
  network(): Promise<NetworkEntry[]>;
  clearNetwork(): void;

  /** Convenience helpers. */
  click(selector: string, opts?: { timeout?: number }): Promise<void>;
  type(selector: string, text: string, opts?: { delay?: number; timeout?: number }): Promise<void>;
  /**
   * Select the options of a `<select>` whose value (or, failing that, trimmed
   * label) is given, then fire `input` and `change`. Resolves to the selected
   * values. Rejects with `SELECTOR_NOT_FOUND`, changing nothing, when no
   * `<select>` matches or a wanted value matches no option.
   */
  selectOption(selector: string, values: string | string[]): Promise<string[]>;
  /**
   * Attach local files to an `<input type=file>`, as a person choosing them
   * would (`input.files` replaced, `input` and `change` fired). Paths must be
   * absolute (the host's working directory is not the caller's) and name
   * regular files; at most 50 MiB per call. Rejects with `SELECTOR_NOT_FOUND`
   * when no file input matches and `EVAL_ERROR` for a bad path or size.
   */
  setInputFiles(selector: string, paths: string | string[]): Promise<void>;
  waitFor(
    selector: string,
    opts?: { timeout?: number; state?: 'attached' | 'visible' | 'hidden' },
  ): Promise<void>;

  /**
   * Read-only cookie listing for the current profile. An `httpOnly` cookie is
   * listed without its value.
   */
  cookies(domain?: string): Promise<Cookie[]>;

  /** Stamp a structured artifact onto the run's manifest. Bodies are written to `--output-dir`. */
  artifact(name: string, body: string | Buffer, mimeType?: string): Promise<{ path: string }>;

  /** Profile metadata (read from `metadata.json`). */
  readonly profile: { name: string; root: string };

  /**
   * Best-effort explicit teardown; a no-op. A per-command host tears down when
   * the script returns; a durable instance's page stays open for the next
   * command.
   */
  dispose(): Promise<void>;
};
```

Type aliases:

```ts
type GotoOptions = { waitUntil?: 'load' | 'domcontentloaded' | 'networkidle'; timeout?: number };
type DomOptions = { accessibility?: boolean; html?: boolean; selector?: string };
type ScreenshotOptions = {
  fullPage?: boolean;
  selector?: string;
  type?: 'png' | 'jpeg';
  quality?: number;
};

interface AccessibilityNode {
  role: string;
  name?: string;
  value?: string;
  description?: string;
  children?: AccessibilityNode[] /* …mirrors Playwright's snapshot */;
}
interface NetworkEntry {
  url: string;
  method: string;
  status?: number;
  requestHeaders: Record<string, string>;
  responseHeaders?: Record<string, string>;
  timing: { startedMs: number; durationMs: number };
  bodyPath?: string;
}
interface Cookie {
  name: string;
  /** Absent for an `httpOnly` cookie. */
  value?: string;
  domain: string;
  path: string;
  expires?: number;
  httpOnly: boolean;
  secure: boolean;
  sameSite: 'Strict' | 'Lax' | 'None' | 'Unspecified';
}
```

Error semantics:

- All `browser.*` methods reject with `Error` whose `code` field is one of `TIMEOUT`, `NAVIGATION_FAILED`, `SELECTOR_NOT_FOUND`, `EVAL_ERROR`, `PROFILE_NOT_READY`, `SITE_MODE_REFUSED`, `INTERNAL`. The original Playwright error message is preserved on `.cause`. `SITE_MODE_REFUSED` (see [Site modes](#site-modes)) also carries `.refusal`: `{ url, method, mode, site, host }`.
- Page-level events that are useful for debugging — `console`, `pageerror`, `dialog`, `permissionrequest` — are tee'd into the run's manifest under `events[]` regardless of whether the script subscribes to them.
- One script runs on an instance at a time: a run on an instance whose run is still in progress ends at once with `PROFILE_BUSY` and touches nothing of that run. The run's timeout (`timeoutMs`) counts from the run's start, its setup included (confining a site pack's run, installing the page event bridge), so a page that hangs before the script starts still ends the run with `TIMEOUT`, and what the run holds is released.

### The injected `ah` global: handing the page to a person

Beside `browser`, a `run-script` script gets an `ah` global with the
host-bridge calls of
[README § `requestHumanAttention` (host bridge)](README.md#requesthumanattention-host-bridge):

```ts
declare const ah: {
  /**
   * Hand the live page to a person (captcha, login wall, bot check, 2FA…)
   * and wait until they are done. Resolves with their response payload when
   * `opts.expect_response` is true, else with `undefined`.
   */
  requestHumanAttention(opts: RequestHumanAttentionOptions): Promise<ResponsePayload | undefined>;

  /**
   * Tell Agent Harbor whether the flow completed after the run's latest
   * handoff (`completed`), with an optional short note.
   */
  reportHandoffOutcome(completed: boolean, detail?: string): void;

  /**
   * Have the page's captcha solved: by the configured solver provider when
   * the session may use one (see Solving a captcha), else by the person, to
   * whom the page is handed as `requestHumanAttention` with kind `captcha`
   * hands it. Resolves `{ via: 'solver', solution }` (the script puts the
   * solution where the page expects it) or, once the person is done,
   * `{ via: 'person', reason }`; rejects as `requestHumanAttention` does.
   */
  solveCaptcha(opts: {
    type?: 'token' | 'image'; // default 'token'
    site_key?: string; // the widget's site key (token captchas; required, 8 to 512 characters, must be on the page)
    action?: string; // the widget's action, if it names one
    image_selector?: string; // the <img> or <canvas> of an image captcha (required for 'image'); the host reads it
    title?: string; // the handoff's title, if it goes to the person
    expires_in_secs?: number; // the handoff's expiry, if it goes to the person
  }): Promise<{ via: 'solver'; solution: string } | { via: 'person'; reason: string }>;
};
```

`requestHumanAttention` rejects with an `Error` whose `code` is
`HANDOFF_DECLINED` (the person declined), `HANDOFF_TIMEOUT`
(`expires_in_secs` passed with nobody finishing), `HANDOFF_CANCELLED` (the
request was withdrawn), `HANDOFF_UNAVAILABLE` (no inbox to raise it in, the
calling `ah` does not answer handoff requests, or the deployment defines no
person credential that could answer it; nothing was raised), `HANDOFF_RATE_LIMITED`
(inside an agent session, the session's bound of handoffs is reached, see
[Bounds](#handing-the-page-to-a-person); nothing was raised) or
`INVALID_ARGUMENT`.
The script keeps its page through the wait, so after a resolve or a
rejection it carries on with the same page. `--timeout` bounds the whole run,
the person's turn included: give a script that may hand off a timeout long
enough for a person.

### Handing the page to a person

How BRW-AREQ2 is met. When a script calls `ah.requestHumanAttention(opts)`:

1. The Electron host starts the page's **remote view**: a control page on a
   loopback port, behind a random 256-bit token, that streams the page through
   CDP screencast and relays the person's clicks and typing back into it
   ([README § User Intervention — Remote Display](README.md#user-intervention--remote-display)).
2. The host asks the `ah browser` process (a JSON-RPC request over its stdio
   link, `requestHumanAttention`) to raise the request. `ah browser`
   publishes a notification through
   [Notification Routing](../Notification-Routing.md) into the local
   daemon's notification store (`AH_DAEMON_DB_PATH`, else the daemon's
   default database). Inside an agent session that `ah browser` is the
   daemon's browser host, not the session's
   ([From inside a sandbox](#handing-the-page-to-a-person), below): kind
   `AutomationCaptcha`, `AutomationTwoFactor`,
   `AutomationLoginExpired` or `AutomationAttention`, addressed to the
   `operator` role of the organization (`AH_TENANT_ID`, else the default),
   with the view's URL in `payload.extras.visual_handoff_url`. It pauses the
   instance's idle reaper ([Automation-Session-Lifecycle § Pausing the reaper](../Automation-Session-Lifecycle.md#pausing-the-reaper)).
3. The person opens the request, drives the page in the view, and says they
   are done (or decline) with the view's **Done** / **Decline** buttons, or by
   answering the request in the signed-in inbox
   (`POST /api/v1/notifications/{id}/respond` with the person's UI
   credential: a `selection` of `decline` or a `boolean` `false` declines;
   any other answer is done). Both end in the same recorded response; nobody
   else can answer ([Who can answer](#handing-the-page-to-a-person)).
4. `ah browser` sees the response (in the store, or from the daemon),
   answers the host, the view closes and the script's promise settles. If
   the run ends first (timeout, error, killed), the request is withdrawn
   (`retracted`).

**From inside a sandbox.** Inside an agent session (`AH_SESSION_TOKEN` is
set) `ah browser` runs no browser of its own. It never starts Electron, never
reads the instance registry or the profile, and never opens the notification
store; the session's sandbox may hide or refuse all of them, and a browser
inside the sandbox would serve a remote view the agent controls. Every
per-page command (`run-script`, `screenshot`, `dom`, `eval`, `network`)
builds its script as outside a session and sends it, with the profile's
name, to the daemon on the token-only session listener
(`AH_DAEMON_SESSION_URL`), presenting the session's capability token. The
daemon runs it in a **browser host** it starts itself, outside every
sandbox: an `ah browser` helper (`ah browser internal-run`, started by `ah
daemon` with the daemon's environment and database) that drives the profile
exactly as a person's `ah browser` at the terminal does, with the profile's
site modes, the script sandbox (Chromium's own sandbox on), the durable
instance, the remote view and the handoff broker. The run's outcome streams
back (NDJSON: keepalive lines while a person works, then the outcome);
artifacts come back as bytes, and the session's `ah browser` writes them
where it may write, inside its sandbox. A token without a listener fails
the command rather than run anything locally.

**Which launches get a session.** A session the daemon's executor launches
gets its token from the executor. A sandboxed agent launched directly (`ah
claude`, `ah codex`, … and `ah agent start` with the local sandbox) that is
granted a browser profile (`--data-source browser-profile:<name>`, on every
direct launcher) gets one from the daemon too: before the agent starts, the
launcher, still outside the sandbox, asks the local daemon over its control
socket (`MintBrowserSession`; the daemon is started as for a recorder, and
answers only a peer it attests as unsandboxed) to start the launch's browser
session. The daemon records it in memory (`crates/ah-rest-server/src/direct_sessions.rs`),
never as a stored session (nothing launches, resumes or lists it), and
answers the agent's environment: `AH_SESSION_TOKEN` (listing only the
granted `browser-profile:` sources the configuration offers to agents),
`AH_DAEMON_SESSION_URL`, `AH_DATA_SOURCE_GRANT` and `AH_SESSION_ID` (the
launch's own id, or one the daemon chose). Both sandbox arms pass them to
the agent as they pass an executor's. The session lives exactly as long as
the launcher's control connection, which the launcher holds until its agent
exits; a launcher that dies, or a daemon that restarts, ends it. An id the
daemon already holds is refused, so a launch never takes over another
session. A launch that already has a token (the executor's), or is granted
no browser profile, asks for nothing; a daemon that cannot be reached or
refuses leaves the agent without a session, and the launcher prints why.

| Route (session listener, session token)      | What it does                                                                                     |
| -------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| `POST /api/v1/browser-runs`                  | Run a script on the session's instance of a profile (created for the run, or `--new` to keep it) |
| `POST /api/v1/browser-instances`             | Start the session's durable instance of a profile (`ah browser instance new`)                    |
| `GET /api/v1/browser-instances`              | The session's instances (`ah browser instance list`)                                             |
| `DELETE /api/v1/browser-instances/{profile}` | Stop the session's instance of a profile (`ah browser instance kill <profile>`)                  |
| `GET /api/v1/browser-handoffs`               | The measurements of the handoffs raised for this session (`ah browser handoffs list`)            |
| `POST /api/v1/browser-network`               | The launch narrows the session's browser network to none (`{"network":"none"}`); never widens    |

The code is `crates/ah-rest-server/src/browser_hosts.rs` (routes,
authorization) and `crates/ah-cli/src/browser_session.rs` (the session's
client, the daemon's hosts, the helper).

- **Which profiles a session may drive.** A browser profile is a data source
  of [Sensitive-Data-Sources](../Sensitive-Data-Sources.md),
  `browser-profile:<name>`, governed like the others ("Session
  availability"): the user's or organization's configuration offers it to
  agents (`[data-sources."browser-profile:<name>"] agent-access =
"granted"`; a repository or workspace layer cannot), and the session's
  launch grants it (its `data-sources`, `--data-source
browser-profile:<name>`), which puts it in the session's capability token.
  Each route that names a profile checks both at the time of the call;
  otherwise `403` (audited as `browser_profile_refused`), and no browser
  starts. Nothing is offered or granted by default. Only `agent-access`
  applies to such a source; the profile's per-site modes are in its own
  `metadata.json`.
- **One session's instances.** A session's instance of a profile is the
  registry entry named `ahs-<digest of the organization and session>-<profile>`;
  the helper finds it by that exact name or creates it with it, never by the
  default resolution, so a session never reaches another session's instance.
  One alive instance per profile still holds: a profile in use by another
  session or a person's instance is `409` (`PROFILE_BUSY`). `--instance`
  does not apply inside a session (an instance is named by its profile), nor
  do `instance info|attach|shell`. A run that creates the instance and is
  not `--new` removes it afterwards, so the profile is free again.
- **The session's end.** The instances a session keeps (`instance new`, a
  `--new` run) are stopped when the session ends, and the handoffs they left
  open withdrawn: the daemon remembers which sessions keep instances (also
  across its own restart, in `browser-session-instances.json` beside its
  database) and checks them every two seconds
  (`ah_rest_server::browser_hosts::spawn_session_reaper`). A session ends when
  its stored status is terminal, or, for a direct launch, when its launcher's
  connection closes. A run is stopped as soon as its session ends, whether
  or not its `ah browser` keeps the connection open: the route watches the
  session every half second for the run's whole length, not only when the
  call starts.
- **The handoff.** The helper's broker raises the request into the store
  itself, with the remote view its own Electron host started, and names the
  session in the insert that creates it (`payload.extras.raised_by_session`,
  from the session id the daemon gave the helper, never from the session).
  A session cannot raise a handoff: there is no such route, so no session
  can name a view, its own page or any other. A run whose session goes away
  (ended, killed, or the connection closed) is stopped, and the open request
  is withdrawn. The daemon registers each helper it starts
  (`crates/ah-rest-server/src/handoff_hosts.rs`) with a random id and a
  256-bit key given to that helper alone (`AH_BROWSER_HANDOFF_HOST_ID`,
  `AH_BROWSER_HANDOFF_HOST_KEY`, taken out of the helper's environment
  before it starts anything); the broker writes
  `payload.extras.raised_by_host = { id, mac }`, the HMAC-SHA256 of the key
  over the organization, the session and the view URL, in the insert. The
  daemon's proxy of the view forwards only for a request whose attestation
  verifies against a helper it is running now.
- **What a daemon-hosted run cannot do.** `browser.setInputFiles` is refused
  (`FILE_INPUT_REFUSED`): the helper reads with the daemon's rights, outside
  the session's sandbox, so a path the script named would be a way out of
  it. A profile the daemon's host does not have is never created. `--service`
  without `--profile` is refused inside a session (discovery reads the
  daemon's profiles directory).
- **The session's network, no wider than its sandbox's.** A session whose
  sandbox has no network (`--allow-network false`, the default) drives no
  browser: `POST /api/v1/browser-runs` and `POST /api/v1/browser-instances`
  are `403` (audited as `browser_network_refused`) and no helper starts, so
  a session without the network never gains the web through the daemon. The
  sandbox's no-network allowance (its model endpoints, [Local-Sandboxing-on-macOS](../Sandboxing/Local-Sandboxing-on-macOS.md) § 7.1)
  is the agent's own model traffic, not a browsing allowlist, so the browser
  gets none of it. A session with the network, or without a sandbox, gets
  the public network only (the daemon reads the session's network from its
  record at each call and gives the helper `AH_BROWSER_SESSION_NETWORK` =
  `public` or `none`; absent or malformed in a daemon-hosted run, the host
  allows none). The launch can run the sandbox with less network than the
  stored request: a third-party Extension set clamps it off, or, on Linux, an
  egress allowlist restricts it to named hosts, which the browser's
  `public`-or-`none` network cannot express, so it is none for the browser.
  A direct launch passes that narrowed value when it asks for its session.
  An `ah agent start` the daemon's executor launches holds the session's
  token already: before its agent starts, whenever its sandbox gives the
  browser no network (whatever its own `--allow-network` says, since the
  daemon reads the stored request instead), it reports that
  (`POST /api/v1/browser-network`, `{"network":"none"}`, audited as
  `browser_network_narrowed`), and it does not start the agent when the
  report is not recorded. The route only narrows (the token is also the
  agent's; any other value is `400`, audited as
  `browser_network_widen_refused`), and the daemon keeps a narrowing for the
  session's lifetime, also across its own restart (in
  `browser-session-networks.json` beside its database; a ledger it cannot
  read stops the daemon rather than widen those sessions)
  (`crates/ah-rest-server/src/browser_network.rs`). A browser instance or
  run keeps the network it started with, so whenever a session's browser
  network becomes none (a narrowing report, or a record that no longer
  allows the network, as a resumed session's may), the instances the session
  kept from an earlier turn are stopped, before the narrowing report is
  answered (a report whose instances cannot be stopped fails, and the agent
  does not start), its running runs are stopped by the same watch that stops
  them at the session's end, and the reaper stops any it finds later
  (`ah_rest_server::browser_hosts::stop_kept_instances`). No instance of a
  session has more network than the session has now. The helper's Electron host routes every request of the
  profile (HTTP, HTTPS, WebSockets, `browser.fetch`, page script, service
  workers) through a filtering proxy of its own on loopback
  (`session.setProxy` with `<-loopback>`, so loopback is not bypassed;
  `electron-app/src/main/browser-automation/egress-proxy.ts`). The proxy
  resolves each name once, checks every address, and connects only to an
  address it checked, so a name that answers the check with a public address
  and the connection with a local one (DNS rebinding) is refused. It refuses
  loopback, unspecified, private (RFC 1918, RFC 6598, `fc00::/7`),
  link-local, multicast, broadcast and reserved addresses, their
  IPv4-mapped, compatible and NAT64 forms, and every address of this host's
  own interfaces, unless the profile's own site modes name the host itself
  (an explicit `siteModes.sites` entry of mode `agent` or `read-only` whose
  `site` is that host and which carries no `source`; `default` does not
  count): an operator who means a profile for an intranet or fixture site
  names each such host there, in the profile's `metadata.json`, which no
  session can write. A mode is a permission to act on a site, not to reach
  this host's networks: a domain entry gives its subdomains its mode, never
  the exception, and an entry a site pack wrote (`source`) never carries it.
  A host the exception admits may be reached on any of its ports but the
  refused ones below. Whatever the site modes say,
  the daemon's own ports (its REST port, which takes the unauthenticated
  single-user path on loopback, and its session listener;
  `AH_BROWSER_DAEMON_PORTS`), the host's DevTools port, the proxy's own port
  and every remote view's port are refused on a local address. A refused
  request is a `network_refused` event; `browser.goto` and `browser.fetch`
  reject with `NETWORK_REFUSED`. A navigation to any scheme but `http(s)`,
  `ws(s)`, `data:`, `blob:` and `about:blank` (or a frame's inline document)
  (`chrome-extension:`, `devtools:`, `file:`, …) is refused, and a page's
  WebRTC sends no UDP and opens no tunnel through the proxy that no web
  request asked for ([Site modes › Side channels](#site-modes)).
- **Bounds.** A session has at most four browser calls running at once
  (`429`, `TOO_MANY_RUNS`, beyond), and the daemon reads at most 64 MiB of a
  helper's output. A session cannot flood the person's inbox with handoffs:
  the daemon's browser host raises a handoff for a session only while the
  session has fewer than four open and raised fewer than twelve in the last
  hour (`ah_notification_routing::session_handoff::check_session_handoff_quota`,
  the check and the insert serialized across the session's helpers by a
  lock beside the store). Past the bound nothing is raised: the script's
  `requestHumanAttention` rejects with `HANDOFF_RATE_LIMITED` and a message
  naming the bound, the run records the handoff as `failed`, and the refusal
  is audited (`ah_audit` event `handoff_rate_limited`).

**Measurements.** Each handoff's measurements live in the request itself,
`payload.extras.handoff`, written when the request is raised and updated as
the person takes over, finishes, and as the run ends:

| Field                                                         | Meaning                                                                                                                                                                           |
| ------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `site`, `page_url`                                            | Host of the page, and its origin and path (no query, fragment or credentials)                                                                                                     |
| `kind`, `title`, `profile`, `instance_id`, `agent_session_id` | What was asked, of which profile and instance, from which agent session (`AH_SESSION_ID`)                                                                                         |
| `challenge_raised_at`                                         | The script called `requestHumanAttention`                                                                                                                                         |
| `taken_over_at`, `takeover_via`                               | The person first attached to or used the remote view (`remote_view`), or answered without opening it (`response`)                                                                 |
| `finished_at`                                                 | The person's answer was recorded (or the handoff timed out or was withdrawn)                                                                                                      |
| `outcome`                                                     | `pending`, `done`, `declined`, `timeout`, `cancelled`, `failed`                                                                                                                   |
| `challenge_to_takeover_secs`, `person_secs`, `person_minutes` | Raised → taken over; taken over → finished                                                                                                                                        |
| `completed`, `completion_source`, `completion_detail`         | Whether the flow completed after the handoff: as the script reported it (`ah.reportHandoffOutcome`, `script`), else from the run (`run`: done and the run ended without an error) |

A handoff the person did not finish (`declined`, `timeout`, `cancelled`,
`failed`) is never `completed` unless the script reports otherwise. The run's
JSON envelope carries each record in `events[]` as `{ "type": "handoff", … }`.
`ah browser handoffs list` prints them, newest first;
`ah browser handoffs export --format json` writes
`{ exported_at, sites: [{ site, handoffs, completed, mean_challenge_to_takeover_secs, person_minutes_total }], handoffs: [...] }`,
and `--format csv` one RFC 4180 row per handoff.

**Who can answer.** Only the person completes or declines a handoff: the
measurements count the person's time, and the agent resumes on their word.
A handoff request is published **person-answered**
(`payload.extras.answer_by = "person"`, in the insert that creates it), and
it is answered in exactly two ways:

- **The remote view's Done / Decline.** The view's server binds `127.0.0.1`
  only, accepts a request only when its `Host` header names that address and
  port (a page that rebinds its own name to loopback is refused), serves only
  paths carrying its 256-bit token, and its WebSocket refuses a foreign
  `Origin`. `ah browser` records a press relayed from the view as the
  person's answer. The person reaches the view either at its loopback URL
  (on the machine that runs it) or through the daemon, from wherever the
  daemon or its WebUI is reachable: `GET /api/v1/notifications/{id}/remote-view`
  serves the control page and `…/remote-view/ws` relays its WebSocket
  (`crates/ah-rest-server/src/handoff_view_proxy.rs`). The daemon admits a
  request there only with the person's UI credential (below), only for a
  `Host` it answers to (an IP literal, `localhost`, the host of its
  configured public base URL or canonical origin, or one listed in
  `AH_DAEMON_ALLOWED_HOSTS`; another is `421`, the DNS-rebinding defence),
  only without a foreign `Origin`, and only for an open person-answered
  request whose view URL is a remote view's loopback URL and which one of
  the daemon's running browser helpers raised (`raised_by_host`, above;
  a request inserted any other way, such as through the loopback
  `POST /api/v1/notifications`, is `404`); it then forwards to that
  `127.0.0.1` port and token alone. The page is served under the daemon's
  own Content-Security-Policy: `sandbox allow-scripts` (an opaque origin, so
  no script of the page ever runs in the daemon's origin), the view's script
  nonce, `connect-src` this host only, `frame-ancestors 'none'`. Its
  WebSocket therefore presents `Origin: null` and no cookie: the page
  carries a one-time ticket the daemon issued with it (`<meta
name="ah-view-ticket">`, sixty seconds, one socket, that notification
  only), which the socket presents (`?ticket=`); a client that is not a
  browser (the desktop app) may instead present the person's credential and
  this host's own `Origin`. The view's token never reaches the person's
  browser. The
  signed-in WebUI lists the open handoffs
  (`GET /api/v1/notifications?recipient_role=operator`) and links each to
  this page.
- **The inbox, signed in as the person.** `POST /api/v1/notifications/{id}/respond`
  accepts an answer to a person-answered request only with the person's UI
  credential: the desktop app's `AhUiToken`, or the WebUI's session cookie on
  a request the WebUI itself made (`Sec-Fetch-Site: same-origin`), the
  credentials of
  [Sensitive-Data-Sources § Daemon authentication as implemented](../Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5),
  which the daemon mints only for an attested, unsandboxed Agent Harbor
  process. No credential, an agent's session or SDK token, an invalid UI
  token, or the cookie on a cross-site request is refused (`403`) and
  audited (`ah_audit` event `person_answer_refused`), and the request stays
  open. On a multi-tenant deployment, opening the view and answering the
  handoff both need the person credential of
  [APR-AREQ6](../Interactive-Login-Requests.md) (☐ planned): a WebAuthn
  assertion with user verification, bound to the handoff's request id, the
  organization, the answering person, the view's generation, the
  handoff's expiry and, for an answer, the answer itself. Without it both are refused. Each assertion is used once. Until a
  deployment offers that credential, or when nobody who may answer has
  registered a passkey, a handoff there is not raised: `requestHumanAttention`
  rejects at once with `HANDOFF_UNAVAILABLE` instead of parking the script
  until `HANDOFF_TIMEOUT`. _Design choice, 2026-12-23._

What the person's answer is bound to: the view's URL is the handoff's
secret. It goes to the script's host and to the person's delivery
(`payload.extras.visual_handoff_url` of the request), and, for `ah browser
real-sites sign-in` only, to the person's own terminal
([Consoles](#the-real-site-suite)), and nowhere else: the
script never sees it, the daemon's notification reads (`GET
/api/v1/notifications[/{id}]`) replace it with a placeholder for every caller
without the person's credential, every sink other than the WebUI inbox (a
chat session, a webhook, email, SMS: none is authenticated as the person)
receives the request with the placeholder and a pointer to the signed-in
inbox, `POST /api/v1/notifications/{id}/reassign` (which moves the request's
deliveries and returns it) is refused (`403`, audited as
`person_answer_reassign_refused`) without the person's credential, and so is
`POST /api/v1/notifications/{id}/acknowledge` (which closes a delivery,
audited as `person_answer_acknowledge_refused`); a route, which a local
caller may write on a single-user daemon, never takes the request out of
the person's inbox: the router delivers it to the inbox whatever the routes
select, and a sink a route adds gets the placeholder;
`ah browser` redacts the token from every
line it logs (the Electron host's JSON-RPC lines are traced at `trace` level;
they appear as `/handoff/<redacted>`), and it leaves the store when the
handoff ends, when its view stops working anyway. Every answer the person
gives writes a proof into the request (`payload.extras.person_answer`: the
SHA-256 of a domain separator, the request's id and the view URL; with
`via` = `inbox` or `remote_view` and the responder `ui:<credential digest
prefix>`, never the secret). `ah browser` accepts an answer only when that
proof matches its own copy of the URL. An answer recorded through the
notification library without the person's path (`record_response`, what any
other `ah` command or an inline sink would use) is refused before it is
written; a row written into the store around the library carries no valid
proof, and the handoff then ends `failed` with the refusal in its record
(`answer_refused`), the script's promise rejecting with
`HANDOFF_UNAVAILABLE`, so it is never counted as the person's.

**Threat model.** Agent Harbor runs agents in a sandbox
([Sensitive-Data-Sources § The sandbox removes every other path](../Sensitive-Data-Sources.md#session-availability-three-conditions-all-required)):
the daemon's database is hidden from it, it reaches the daemon only through
its session capability token, and it cannot mint a UI credential. Defended,
for such an agent and for the script:

| Agent-side channel                                                     | Outcome                                                                                                                                                                              |
| ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| The script (`run-script`): `browser.*`, `ah.*`, the realm it runs in   | No answer call, no Node.js, no network of its own; no files in a session's run (the daemon's host refuses `browser.setInputFiles`) ([Sandboxing and safety](#sandboxing-and-safety)) |
| The daemon's `/respond` without the person's credential                | Refused and audited; the request stays open                                                                                                                                          |
| Reading the view URL from the daemon                                   | Placeholder in its place                                                                                                                                                             |
| Routing or reassigning the request to a sink it reads                  | Non-inbox sinks get the placeholder; `/reassign` without the person's credential is refused                                                                                          |
| Routing it away from the inbox, or acknowledging it there              | The inbox delivery stays whatever the routes say; `/acknowledge` without the person's credential is refused                                                                          |
| The notification routes with its session or SDK token                  | Refused on both daemon ports (session token by the data-auth layer, SDK token by the SDK route allowlist)                                                                            |
| Raising a handoff of its own through the daemon, with a page it serves | Not a route: only the daemon's browser host raises a handoff, with the view it started (`POST /api/v1/browser-handoffs` is `405`)                                                    |
| Driving a browser profile it is not granted                            | `403` unless the configuration offers `browser-profile:<name>` and the launch granted it; no browser starts                                                                          |
| Another session's browser instance or handoffs                         | Unreachable: instances are named by a digest of the session, the listing filters by the raising session                                                                              |
| The live page through the daemon's proxy                               | Needs the person's UI credential; a session or SDK token, the cookie on a cross-site request, a foreign `Host` or `Origin` are refused                                               |
| The host's loopback and local network through the daemon's browser     | Refused by the address actually connected to, unless an operator entry names that exact host; the daemon's ports, DevTools and the views never                                       |
| A session without the network asking the daemon to browse              | `403`: a session whose sandbox has no network drives no browser                                                                                                                      |
| A page of its own put in front of the person through the daemon        | Not proxied: only a handoff a running daemon helper attested is served, and in an opaque origin (CSP `sandbox`)                                                                      |
| Keeping a browser instance past the session's end                      | Stopped when the session ends; a run is stopped as soon as its session ends                                                                                                          |
| `browser.setInputFiles` in a run of the daemon's host                  | Refused (`FILE_INPUT_REFUSED`), per-run page and durable instance alike: the host reads outside the session's sandbox                                                                |
| `ah browser instance info\|attach\|shell` inside a session             | Refused before reading anything: they read the host's instance registry and would hand out a host shell                                                                              |
| Flooding the person's inbox with handoffs                              | At most four open and twelve an hour per session; past that `HANDOFF_RATE_LIMITED`, nothing raised, audited                                                                          |
| Claiming the captcha capability, or spending past the solver's cap     | The daemon's browser host reads the session's own grant from the daemon's database, by the session id the daemon gave it; the cap is checked and reserved under a lock               |
| Having another site's captcha solved under a site's grant              | The page URL is the host's; the site key must be on the page and the image is read from it by the host; no solution is handed back once the page left its site                       |
| Its browser reaching a network its launch's sandbox does not           | The launch reports a narrowed network before the agent starts; the route never widens                                                                                                |
| The notification library from any `ah` process (`record_response`)     | Refused (`PersonAnswerRequired`); the request stays open                                                                                                                             |
| A row written into the store around the library, without the view URL  | Not the person's answer: the handoff ends `failed`                                                                                                                                   |
| The view without its token                                             | `404`                                                                                                                                                                                |
| `ah browser`'s logs and output, at any log level                       | Token redacted                                                                                                                                                                       |

Not defended: a process of the same OS user **outside** a sandbox (an agent
launched with the sandbox off, or anything else the user runs) can read the
daemon's database while the handoff is open, take the view URL and answer as
the person, as it can read anything else the user can; Agent Harbor does not
defend against such a process anywhere. A script run by such an unsandboxed
`ah browser` can do the same through `browser.setInputFiles`, which reads
any file the host process can. Nor is a process that can debug the
`ah browser` process or its Electron host (`ptrace`, `task_for_pid`), which
hold the URL and the broker key in memory while the handoff is open; nor a
same-user process outside a sandbox that writes the routes or the store
around the daemon.

Nor is a person who picks a file in a native file chooser a page opens in
a daemon-hosted run: the chooser appears on the desktop of the daemon's host,
and the file goes to the page only if a person there chooses it.

**Where the person sees a handoff.** The person's inbox is Notification
Routing's: the signed-in WebUI's dashboard lists the open handoffs
(`GET /api/v1/notifications?recipient_role=operator&open=true&kind=<the
four handoff kinds>`) with their timings (requested and how long it has
waited, when the person took over and after how long, the person's time so
far), and the handoffs that ended in the last day with their final timings
(the person's time, how it ended, whether the flow completed;
`webui/shared/src/components/inbox/BrowserHandoffCard.tsx`). `ah inbox list`
lists the open handoffs after the selector's items
([CLI/inbox.md](../CLI/inbox.md#ah-inbox-list)); `ah browser handoffs
list|export` reads every handoff's measurements.

**Limits as built.** A direct launch's browser session lives in the
daemon's memory: a daemon that restarts while the launch runs ends it, and
the agent's later `ah browser` calls are refused (`401`) for the rest of the
launch. Inside a session `browser.setInputFiles` is refused rather than
given the files the session itself may read, and `instance info|attach|shell`
are refused (a session's instances are named by profile and listed with
`instance list`). The daemon's proxy of the view admits the hosts listed
above; a deployment reached under another name lists it in
`AH_DAEMON_ALLOWED_HOSTS`.

### Solving a captcha

How the captcha half of BRW-AREQ3 is met. A script calls
`ah.solveCaptcha(opts)` where it would call `ah.requestHumanAttention` with
kind `captcha`. The Electron host sends the `ah browser` that runs the
browser a `solveCaptcha` host request (the stdio link the handoff uses; the
host is told it may, `hostRequests`, and an `ah` that does not list it gets
none: the page goes to the person). That `ah browser` runs outside every
sandbox; for an agent session it is the daemon's browser host (`ah browser
internal-run`), which the daemon starts with the session's id, so a session
cannot claim anyone's grant, its own included, by what it sends. It decides,
in this order, and the first check that fails sends the page to the person
(the answer's `reason`), audited (`ah_audit` event `captcha_solve_refused`):

1. **The site's mode** (`site_mode`). Only a site in mode `agent` is given to
   a solver. An `operator-only` site's page is never loaded in the first
   place; a `read-only` site is not solved either, because a solve is an
   outward step taken to act on the site.
2. **An agent session** (`no_session`). A person's `ah browser` at the
   terminal has no session and so no grant: the person solves it.
3. **A provider** (`no_provider`, `provider_unavailable`, `provider_suspended`). `[captcha-solver]`
   of the user's or organization's configuration
   ([Configuration.md § `[captcha-solver]`](../Configuration.md#captcha-solver-section));
   none is configured by default. Its secret is a vault service credential
   (`credential = "vault:<name>"`), read with the daemon's vault, never from
   the repository or the configuration file.
4. **The captcha capability** (`no_capability`, `cancel_window`). The
   session's own `solve_captcha` grant in force (a workspace default the
   session has not been given yet becomes one first, as for any granted step)
   ([Interactive-Login-Requests.md APR-AREQ4](../Interactive-Login-Requests.md#apr-areq4-the-operator-grants-a-session-capabilities-within-limits-at-two-layers-statusapproved)),
   whose `sites` limit, if any, names the page's host, read from the daemon's
   database (`ah_rest_server::handlers::session_capabilities::reserve_captcha_cover`).
   The attempt is recorded as a use of the grant, with an entry in its audit
   trail, and each outcome (solved and its cost, failed, the cap reached) is
   added to that trail. A grant with a cancel window does not cover a solve:
   a captcha expires in minutes and the page waits on it, so it cannot wait
   out a window; a grant meant for captchas sets `cancelWindowSeconds: 0`
   (the solve is then not announced in the inbox, and still audited). A
   grant with amount caps does not cover a solve either: a captcha states no
   amount before the provider answers; the provider's monthly cap bounds the
   spend.
5. **The monthly caps** (`cap_reached`, `cap_unavailable`). An
   organization may set a monthly cap for itself and one for each of its
   members, and a user may set one for themselves
   ([Configuration.md § `[captcha-solver]`](../Configuration.md#captcha-solver-section)),
   and a provider has at least one. The requesting user's cap is the lower of
   their own cap and the organization's per-member cap, whichever of them are
   set. For each cap, the provider's spend this calendar month (UTC) under
   that cap, plus `max-cost-per-solve-minor`, must not pass it. The check and the reservation are one transaction on the
   captcha ledger on the server that holds the session's grant (per provider,
   currency and month, for the organization and for each of its users), which
   every daemon of the organization spends through. A solve is reserved only
   when it fits both the organization's cap and the requesting user's cap,
   whichever of them are set, so concurrent runs on any number of machines
   cannot overshoot either. A daemon that cannot reach the server refuses
   (`cap_unavailable`) rather than spend unreserved, and a ledger that cannot
   be read refuses rather than starts empty. A refusal is audited as
   `captcha_spend_cap_reached`, naming the cap it would pass
   (`organization` or `user`).

   **How it is built** (AQ12). Steps 3 to 5 are one call from the helper to
   the daemon that started it, which holds the session's grant: `POST
/api/v1/browser-helpers/captcha-reservations` with `{ site, attemptId }`
   (`ah_rest_server::captcha_ledger`). The call names no organization,
   session, user, provider or cap: the daemon registered the helper with a
   random id and 256-bit key bound to the organization and session it serves
   (the handoff attestation of [Handing the page to a person](#handing-the-page-to-a-person)),
   and the helper sends the id (`X-Ah-Helper-Id`) and the key's HMAC over the
   route and the body's SHA-256 (`X-Ah-Helper-Mac`). The daemon resolves the
   provider and its caps from its own layers: the organization's layer in its
   database (`monthly-cap-minor`, `monthly-cap-per-user-minor`) and its own
   file layers (the user's `monthly-cap-minor`); the requesting user is the
   session's owner as its database records it (`local-owner` for a session no
   user created). It answers `reserved` with the reservation's id, the grant
   that covers it and the provider to call (its URL, credential name,
   currency, `max-cost-per-solve-minor` and timeout), or `refused` with the
   reason. The ledger is three tables of the daemon's database
   (`captcha_ledger_spend`, `captcha_ledger_reservations`,
   `captcha_ledger_suspensions`); the reservation's transaction inserts the
   reservation first (on SQLite that takes the write lock before the spend is
   read; on PostgreSQL an advisory lock per organization, provider, currency
   and month serializes it), checks the suspension and each cap, and adds the
   reservation to the organization's row and the user's. A helper the
   daemon gave no ledger URL, or one whose call fails, refuses
   `cap_unavailable` and calls no provider.

   **Where the organization's ledger is.** Those tables are the ledger only
   of the servers that use that database: one daemon, or the replicas of
   one hub. A workstation daemon has a database of its own, so it is not
   how the daemons of an organization on several machines share a ledger.
   What each of them holds (2026-12-13):
   - A session started on a workstation daemon, its capability grants
     (`capability_grant` rows of `login_requests`) and that daemon's copy of
     the organization's configuration layer (`Scope::DbOrg` fragments) are
     in that daemon's database only; no grant or organization fragment is
     synchronized with a hub. The hub the daemon catalogs receives a mirror
     of the session (`PUT /api/v1/sessions/{id}/direct`, a `direct_sessions`
     row naming the origin device, `X-AH-Device-Id`, and the user the
     daemon's credential authenticates), not its grants.
   - A session a hub places on a fleet executor has its row on the hub,
     none on the executor's daemon, so that daemon's browser host does not
     serve it; solving a captcha for such a session is not supported.
   - No single configuration key names "the organization's server": each
     feature names a `[servers.<name>]` entry of its own (`remote-server`,
     the control plane the daemon enrolls with;
     `credentials.account-limits.sync-server`, the hub that collects account
     limits).

   **The organization's server ledger** ([AQ13](../../milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org)).
   A daemon whose organization keeps its ledger on another server
   (`captcha-solver.ledger-server`, a `[servers.<name>]` entry;
   [Configuration.md § `[captcha-solver]`](../Configuration.md#captcha-solver-section))
   answers its helper's reservation this way:
   1. It checks the session's grant itself, in its own database (step 4):
      grants stay on the daemon that holds the session.
   2. It forwards the reservation to that server, `POST
/api/v1/captcha-ledger/reservations` with `{ sessionId, site,
attemptId, userOwnCapMinor? }`, authenticated with its own credential
      for that catalog entry and its device id (`X-AH-Device-Id`).
   3. That server reserves only for a session whose mirror it holds from
      that device (the `direct_sessions` row the daemon's session mirror
      wrote); a session it does not mirror, or mirrors from another device,
      is refused. It counts the reservation under the user that mirror
      records, reads the provider, its suspension, the organization's cap
      and the per-member cap from its own organization layer, takes
      `userOwnCapMinor` as the user's own cap (which can only lower the
      user's cap), and reserves in one transaction on its ledger.
   4. The settlement is forwarded the same way (`POST
/api/v1/captcha-ledger/settlements` with `{ sessionId, reservationId,
costMinor?, attemptId }`); that server settles only a reservation it
      made for that device's mirrored session, once.

   A daemon that cannot reach that server, or gets no answer it can read,
   refuses `cap_unavailable` and never reserves in its own tables. A user's
   layer cannot unset or redirect a `ledger-server` the organization's layer
   names.

**What goes to the provider is the page's.** The Electron host, not the
script, gives the page URL (the top-level page's). A token captcha's
`site_key` must be on the page: in the URL of the page or of one of its
frames (the widget frames of the common services carry their key), or the
whole value of an attribute of an element of the top-level document
(a `data-site-key` attribute and the like); otherwise the page goes to the person
(`site_key_not_on_page`) and the provider is not asked. An image captcha's
image is read by the host from the `<img>` or `<canvas>` the script names
(`image_selector`; a script cannot pass an image), and one it cannot read
(missing, not loaded, cross-origin) goes to the person
(`image_not_on_page`). The host sends the provider only the image of a
challenge widget that it recognizes itself, read from that widget's own frame
and origin, together with the site's host and no path (☐ planned). An image in
any other element goes to the person (`challenge_not_recognized`). _Design choice, 2026-12-23._ The probes run in an isolated world, so no page
script, the run's own `browser.evaluate` included, can replace the DOM
methods they call; the DOM itself is shared, so they bind the request to
what the page holds, not to who put it there. A token is bound to its site
by the captcha service itself, which serves a key only on the domains its
owner listed, for the page URL the provider is given. A solution comes back
only while the top-level page is still on the site it was asked for; a page
that left it meanwhile goes to the person (`page_changed`), and the cost
stays counted. Each attempt's audit names the site key.

Then the provider is called once (`captcha_solve_attempted`); the cost it
reports replaces the reservation (`captcha_solved`, with the cost). A
provider that fails (`solver_failed`, audited as `captcha_solve_failed`)
sends the page to the person; the cost it reports is counted, and when it
reports none (a timeout, a broken connection) the whole reservation stays
counted, as it does when the run ends mid-solve: the ledger errs on the side
of spending less. A settlement names the reservation it settles (`POST
/api/v1/browser-helpers/captcha-settlements` with `{ reservationId,
costMinor?, attemptId }`, attested like the reservation), and the ledger
settles each reservation once, so a settlement sent again (a retry after a
lost answer) changes nothing (`already_settled`). Approved — Zahary Karadjov, 2026-12-03: a reported cost above `max-cost-per-solve-minor`,
of a solve or of a failure, is counted as charged, audited as
`captcha_overcharged`, and suspends the provider for the organization: every
later captcha of the month goes to the person (`provider_suspended`) until an
administrator of the organization re-enables it, which is audited too. The secret and the solution are never logged; the script
receives the solution, nothing else does.

**Re-enabling a suspended provider.** `POST
/api/v1/captcha-solvers/{provider}/reenable` with an optional
`{ "month": "YYYY-MM" }` (this month when absent) lifts the provider's
suspension for the caller's organization in that month. Only a person
holding `org.change` may, with the person credential (an agent's
credential and an API key are refused), as for a change of the capability
policy. It answers `404` when the provider is not suspended that month, and
is audited as `captcha_provider_reenabled` with the person. The CLI is

```bash
ah browser captcha-solver reenable <provider> [--month YYYY-MM] [--json]
```

which asks the local daemon with the person's credential the daemon mints for
the command on its control socket. A later overcharge suspends the provider
again.

**The generic HTTP wire format** (`adapter = "http"`, the only adapter Agent
Harbor ships; a service with another API sits behind a small bridge that
speaks this one). One request per solve, never redirected (the secret goes
to the configured URL only):

```http
POST <url>
Authorization: Bearer <secret>          (when `credential` is set)
Content-Type: application/json

{ "type": "token" | "image", "site": "<page host>", "page_url": "<origin and path>",
  "site_key": "…", "action": "…", "image_base64": "…" }
```

A `2xx` answer is `{ "solution": "<at most 64 KiB>", "cost_minor": <integer> }`
(`cost_minor` in the configured currency); any other is a failure,
`{ "error": "…", "cost_minor": <integer, if charged> }`. An answer above
1 MiB, or without both fields, is a failure. `cost_minor` is a non-negative
integer; a value that is not one counts as no report, so the whole
reservation stays counted, and a value above `max-cost-per-solve-minor` is
an overcharge (above). The code is
`crates/ah-cli/src/browser_captcha.rs` (the provider interface
`CaptchaSolverProvider`, `HttpCaptchaProvider` and the decision; the ledger is the server's).

### The real-site suite

`ah browser real-sites` is the live suite of BRW-AREQ1: it runs a read-only
flow against each site of a list the operator writes, and reports per site
whether the flow passed, met a challenge or was blocked. The list is the
operator's, never the repository's; the suite is opt-in and **never runs in
CI**. Every run also checks each installed site pack's health check
([Site packs' health checks](#site-packs-health-checks)).

```text
ah browser real-sites [--site ID]... [--pack EXTENSION/PACK]... [--output-dir DIR] [--capture-dir DIR] [--json]
ah browser real-sites schedule install --every <DUR> | remove | status
ah browser real-sites sign-in --site ID [--timeout SECS]   # a console: the person signs in once
just browser-real-sites [ARGS...]      # builds ah, then runs the command above
```

**Where the site list comes from.** A TOML file named
`browser-real-sites.toml` in the user's configuration. The first of these
that exists is used:

1. `$AH_HOME/browser-real-sites.toml` when `AH_HOME` is set (and then only
   that path);
2. the directory of the user configuration file
   ([Configuration.md](../Configuration.md), `AH_USER_CONFIG_LOCATION` and
   `user-config-location` included): on macOS by default
   `~/Library/Application Support/agent-harbor/`, on Linux
   `~/.config/agent-harbor/`;
3. `$XDG_CONFIG_HOME/agent-harbor/` (or `~/.config/agent-harbor/`).

The configuration file itself may be read-only (a Nix-managed symlink); only
its directory needs to hold the suite file. With no file and no installed
site pack the command fails and lists the paths it looked at; there is no
default list and no repository fallback. With no file but an installed pack,
it runs the packs' health checks with the default retries, timeout and
pacing. A file may list no `[[sites]]` at all and only set those defaults
for the packs. A suite file, or a report directory, inside a git work tree is
refused; a relative `--output-dir` is resolved against the current directory
and through symbolic links first.

**When it refuses to run.** With `CI` or `GITHUB_ACTIONS` set to anything
non-empty, and inside an agent session (`AH_SESSION_TOKEN`): the suite loads
live third-party sites and is the operator's, run by hand or from the
operator's own schedule ([On a schedule](#on-a-schedule)). No CI recipe or
workflow runs it.

**The file.**

```toml
[defaults]                 # values a site may override
query = "server memory"    # a neutral search term
results = 3                # result pages to open (1-10)
retries = 1                # retries of a blocked site (0-3; default 1)
timeout_secs = 300         # per attempt (10-300: the host runs a script 5 min at most)

[pacing]                   # person-like pauses, uniform in [min, max]
min_delay_ms = 4000        # between page loads, and between sites
max_delay_ms = 12000
retry_delay_ms = 60000     # before a retry, plus up to 50% jitter
settle_ms = 1500           # after a page's DOM is ready, before it is read

[[sites]]
id = "shop-a"                      # a-z, 0-9, '-'; names the profile and report
class = "dealer-shop"              # dealer-shop | classifieds | server-auction | hosting-console
start_url = "https://shop.example/"
mode = "read-only"                 # read-only | agent: the site's profile mode
# site = "shop.example"            # default: start_url's host without "www."
# search_url = "https://shop.example/search?q={query}"   # else the start page's GET form
# result_link_pattern = "/product/"                       # a JavaScript regex on path+query
# result_link_selector = "main a[href]"
# listing_selector = ".product-detail"                    # present only on a listing page
# price_selector = ".product-detail .price"               # its text (or content) holds a digit
# availability_selector = ".product-detail .stock"
# listings_on_results = true        # the results page holds the listings (needs listing_selector)
# sign_in_url = "https://shop.example/login"              # for `sign-in` only (a console)
# query, results, retries, timeout_secs as in [defaults]
```

Unknown keys are refused, as is `mode = "operator-only"` (the suite would
load a site agents may not use), and a site `id` starting with `pack-`, which
names the site packs' health checks.

**The flow.** One `ah browser run-script` per attempt, on a fresh durable
instance of the site's own persistent profile `real-sites-<id>` (created on
first use; its cookies persist between runs, its instance is stopped after
each attempt). Its steps, with a paced pause before each after the first:

1. load `start_url`;
2. search: load `search_url` with the URL-encoded query, or, without it, the
   URL the start page's first GET form with a text field would submit (its
   action, hidden fields and the query), loaded with `goto`; a POST form is
   never used, nor a GET form with a password field, a GET form whose action
   is one of the pages step 3 leaves out (a sign-in or newsletter form), or
   any form of a start page that is itself such a page (a redirect to a
   sign-in page);
3. collect the results page's same-site links (in the main content first),
   leaving out sign-in, account, cart, checkout, messaging and similar
   pages, and load the first `results` of them;
4. on each result page, decide whether it is a **listing**, and if so
   capture it and read whether its price and availability are readable
   (below).

Every step is a `browser.goto` (a GET). The flow never clicks, types,
submits a form, signs in, accepts a banner or sends a message. As defence in
depth the profile's `siteModes` are `{ "default": "read-only", "sites": [{
"site": <site>, "mode": <mode> }] }`, so the Electron host refuses any unsafe
request the pages themselves send ([Site modes](#site-modes)).

**Listings.** A configured `listing_selector` is waited for (up to 10 s)
on each page before it is judged, as a catalog may draw its listings by
script, and a configured `price_selector` is given the same time to hold a
digit; a selected element's text is its `content` attribute, else its
text, else, for a web component, its open shadow root's text. With `listings_on_results`, the results page itself is the listing
(a catalog or auction list with no page per listing): it is read and
captured as listing `0`, and no result link is opened. Otherwise a result
page is a listing when, in this order: the site's
`listing_selector` matches on it; it carries schema.org `Product` (or
`ProductGroup`, `IndividualProduct`, `Vehicle`), `Offer` or `AggregateOffer`
markup, as JSON-LD or microdata; or it was reached through a link that
matched the site's `result_link_pattern`. Its price is readable when
`price_selector` finds an element whose text (or `content`) holds a digit,
else when its schema.org offer has a `price`, `lowPrice`, `highPrice` or a
`priceSpecification.price` (or microdata `itemprop=price`, or an Open Graph
`product:price:amount`); its availability is readable when
`availability_selector` finds an element with text, else when the offer has
an `availability` (or microdata `itemprop=availability`). The availability
is also normalized to a token: `in_stock`, `out_of_stock`, `limited`,
`preorder`, `backorder` or `unknown` (schema.org's
[ItemAvailability](https://schema.org/ItemAvailability) names first, then
common shop words).

**Consoles.** A `hosting-console` site's pages are behind a sign-in, and the
suite never signs in: a page that redirects to a sign-in page (by its path:
`login`, `signin`, `sso`, `auth`, …) when the URL loaded was not one ends
the flow with `error` / `sign_in_required`, not retried. The operator signs
the site's suite profile `real-sites-<id>` in once with
`ah browser real-sites sign-in --site <id>`: it loads the site's
`sign_in_url` (a GET) and hands the page to the person with
`ah.requestHumanAttention` (kind `login_expired`; the inbox request and the
remote view of [Handing the page to a person](#handing-the-page-to-a-person)).
While the page waits on the person, and only there, the site's own
`siteModes` entry (`read-only`) counts as `agent`, so the sign-in form the
person submits through the remote view may post; the script itself only
loads the page and waits. The widening is never written anywhere:

- the profile's `metadata.json` keeps the configured modes throughout; the
  sign-in writes only those, once, before it starts;
- the sign-in runs its script in an Electron host it starts itself for the
  run (never a durable instance's host, which other commands reach) and
  tells it, over that host's stdio link, which site to widen
  (`sessionEvalScript` option `personSignIn`). The host accepts it only for
  an explicit `read-only` entry of the profile's modes, applies it only to
  requests the run's own windows send while its `ah.requestHumanAttention`
  waits, and drops it when the handoff settles and when the run ends. The
  page loads read-only, and a request no window owns (a service worker's)
  is never widened;
- `ah browser run-script` has no flag for it, a script cannot set its run's
  options (an unknown `ah.requestHumanAttention` option is dropped), and a
  durable instance's host refuses an eval that names it, so no agent
  script can ask for it;
- every other `ah browser` command on the profile, at any moment during or
  after the sign-in, reads the configured modes and runs under them, and a
  sign-in that is killed or crashes leaves nothing widened.

A profile that an earlier version's sign-in left widened on disk with its
`realSitesSignInPending` record (process id and start time, and the
`siteModes` to put back) is still put right: the next `ah browser` command
on the profile, the next suite run or the next sign-in finds a record whose
process is gone and restores the recorded modes (all read-only when the
record is unreadable) before anything drives the profile.

**The person's time.** The person has the run's `--timeout` less 30 s:
by default 1800 s, at most 3600 s, so a person who works asynchronously
can come to the request well after it is raised. Every other script run is
held to the host's five minutes; only a run that carries `personSignIn`
may ask the host for up to an hour (`maxScriptTimeoutMs` in
`electron-app/src/main/browser-automation/site-modes.ts`), and that option
reaches only the Electron host the sign-in starts for itself, with its own
fixed script, so no agent script can get the longer limit. The sign-in's
page is opened with `keepOpen` (its session timeout stays within the
host's limit) and goes with the run. **Where the person opens it.** When the local daemon runs, the sign-in
registers with it as the host of its handoff's view: it asks the daemon's
control socket for a connection-bound `AhUiToken` (minted only for an
attested, unsandboxed Agent Harbor process) and presents it to
`POST /api/v1/browser-handoff-hosts`, which answers a registration id and
key (`crates/ah-rest-server/src/handoff_hosts.rs`, "A person's terminal
command"). The request it raises carries `raised_by_host` = `{ id, mac }`,
the HMAC of that key over the organization, the empty string in place of
a session (it names no `raised_by_session`) and the view URL, as a
daemon helper's request does. The daemon's proxy of the view
(`/api/v1/notifications/{id}/remote-view`, the inbox's Open) then serves
it under every check it applies to a helper's (an allowed `Host`, no
foreign `Origin`, the person's UI credential, loopback upstream only), and
only while the token the registration was made with is live: the token is
revoked when the sign-in's control connection closes, however the sign-in
ends, and the sign-in also removes the registration
(`DELETE /api/v1/browser-handoff-hosts/{id}`). The route takes only the
person's `AhUiToken`, never the WebUI cookie or a request with an
`Origin`, and holds at most 16 live registrations; a registration attests
only a request that names no session, and a helper's key never attests
one that does not name its session. Without a running daemon there is no
inbox to open it from either. As soon as the request is in the store, the
sign-in prints to its stderr the inbox request's id and until when it is
open, how to list it (`ah inbox list --kind browser_handoff`), the
daemon's route to its view (or that no daemon serves it, and, when the
registration was refused, why) and the remote view's loopback address,
which works on the machine itself (from another, through a forwarded
port). The address carries the view's token: it goes to the terminal of
the person's own command only (the sign-in refuses to run inside an agent
session, and an unsandboxed process of the same user could read it from
the store anyway) and is never logged.

**Whether it signed in.** Where the person left the page proves nothing:
they may press Done on a bot-check interstitial or any account page that
is no sign-in page. After the person's turn the sign-in loads the site's
`start_url` (a GET, read-only again) with the suite's own flow in its
sign-in check mode (`signInCheck` in
`crates/ah-cli/src/browser_real_sites_flow.js`), so it is judged by the
suite's own sign-in and challenge rules. It is signed in only when the
start page opens on its own host, is not redirected to a sign-in page and
is not a challenge page. Otherwise the result is not signed in, with a
reason: `still_on_sign_in`, `interstitial` (a challenge page),
`left_the_start_page` (it opened on another host, an account host of the
same site after an OAuth redirect, say; `start_url` should be a page of the
console's own host, and the command's error and its `--json` `hint` say so,
naming the host the start page opened on), `start_page_failed`, or the
handoff's own `declined` or `timeout`; the command then exits 1. The session
cookie must outlive the browser (a persistent cookie, as consoles' "stay
signed in" sets), since each suite attempt starts a fresh instance of the
profile. The suite then reads the signed-in console pages with GETs only,
like any other site. The hermetic test
`real_site_suite_console_class_after_person_login` (`crates/ah-cli/tests/browser_handoff.rs`)
drives a fixture console this way;
`real_site_sign_in_window_holds_agent_scripts_to_the_configured_mode`
(same file) holds the sign-in's page load at the fixture and runs an agent
script on the profile meanwhile: its post is refused;
`real_site_sign_in_killed_mid_window_leaves_the_site_read_only` kills a
sign-in in that window and shows that an agent script on the profile then
cannot post; `an_agent_handoff_cannot_ask_for_the_sign_in_widening` shows
that a script's own handoff, whatever options it passes, does not let the
person's form post;
`real_site_sign_in_done_on_an_interstitial_is_not_signed_in` has the person
press Done on a bot-check interstitial in front of the sign-in page (an
account path with no sign-in word) and the sign-in report
`still_on_sign_in`;
`real_site_sign_in_whose_start_page_moves_host_says_to_point_start_url_there`
has the console's start page, once signed in, open on an account host and
the sign-in report `left_the_start_page` with that hint;
`real_site_sign_in_outlasts_the_hosts_script_limit`
lowers the host's general limit to 20 s (`AH_AUTOMATION_MAX_SCRIPT_TIMEOUT_MS`,
which can only lower it): an agent script asking for longer is refused, and
a person who comes to the sign-in after 25 s still signs in;
`real_site_sign_in_view_opens_through_the_daemon` runs the real `ah daemon
serve`: the sign-in's request is attested, the daemon's route serves its
live page to the person's token and refuses it without one, and the
registration route refuses anything but the person's token. No real
console is signed in by a test.

**Captures.** Each listing is captured as `listing-<index>.png` (a viewport
screenshot) and `listing-<index>.json` (its title, URL, price text,
availability text and token) in the run's capture directory,
`<capture dir>/<site id>/attempt-<n>/`. The capture directory is
`--capture-dir`, by default `browser-real-sites/captures/<UTC time>/` beside
the reports directory (under `$AH_HOME`, or the local data directory). It is
refused inside a git work tree and inside the report directory, so a report
directory can be shared whole while the captures stay private. Its
directories are `0700` and its files `0600`. The report counts captures; it
never names or quotes them.

**Classification**, at the first step that is not an ordinary page:

| Outcome     | When                                                                                                                                                                                                                                                                                   | `reason`                                                                                                                                                                                    |
| ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `challenge` | a visible captcha widget (not an invisible, score-only one), or a bot-check interstitial; or a consent overlay where the flow finds no search form or no result links (never clicked)                                                                                                  | `captcha`, `interstitial`, `consent_wall`                                                                                                                                                   |
| `block`     | HTTP `403` or `429`, an access-denied page, or a connection that is refused, reset or closed without a response (Chromium's error page)                                                                                                                                                | `http_403`, `http_429`, `access_denied_page`, `connection_refused`, `connection_failed`                                                                                                     |
| `pass`      | every step loaded an ordinary page, and at least one opened page was a listing whose price and availability were both readable                                                                                                                                                         | none                                                                                                                                                                                        |
| `error`     | the flow could not be judged: another `4xx`/`5xx`, no search form, no result links, a timeout, a refused request; or no opened page was a listing, or none read both its price and its availability, or a configured selector the page rejects, or a page redirected to a sign-in page | `http_<status>`, `no_get_search_form`, `no_result_links`, `timeout`, `site_mode_refused`, `no_listing_found`, `price_or_availability_unreadable`, `invalid_selector`, `sign_in_required`, … |

`connection_failed` is a load that reached no response page: the automation
host's error page does not name the network error, so a refusal and, say, a
name that does not resolve read the same. A challenge is recorded, never
handed off or solved, and never retried. A
`block` (or `error`) is retried at most `retries` times after
`retry_delay_ms`, then the suite moves on to the next site; an `error` whose
flow ran to its end and judged the listings (`no_listing_found`,
`price_or_availability_unreadable`, `invalid_selector`, `sign_in_required`) is not retried, as
another attempt would load the same pages to the same end.

**The report.** In `--output-dir`, by default
`$AH_HOME/browser-real-sites/reports/<UTC time>/` when `AH_HOME` is set,
otherwise `<local data dir>/agent-harbor/browser-real-sites/reports/<UTC
time>/` (`~/Library/Application Support/…` on macOS, `~/.local/share/…` on
Linux), mode `0700`: `report.json` (the run), `sites/<id>.json` (one site)
and `summary.txt` (a line per site). A site's report holds its class, mode,
site host, outcome and reason, and per attempt the start time, wall time,
exit status and, per step, its kind (`start`, `search`, `result`), HTTP
status, milliseconds, the title's length and whether a consent overlay was
seen. It never holds page content: no result URL, no title, no text, no
listing's price or seller; result links are counted (`results_found`,
`results_opened`). Per attempt, `listings` holds one entry per listing
opened: its result `index`, `detected_by` (`selector`, `schema_org`,
`pattern`), `price_readable` and `availability_readable` (booleans),
`price_via` and `availability_via` (`selector`, `schema_org`), the
`availability` token and `captured`; `captures` counts the listings whose
screenshot and snapshot are both on disk. The price itself and the
availability text are only in the capture. The run-script's own diagnostics, which may quote URLs,
are discarded.

The command prints the summary (or, with `--json`, the report), the report
and capture directories on stderr, and exits
`0` when every site was classified, `3` when a site's outcome is `error` (the
report is still written). The code is
`crates/ah-cli/src/browser_real_sites.rs` and its flow script
`browser_real_sites_flow.js`; the hermetic tests are
`crates/ah-cli/tests/browser_real_sites.rs` (loopback fixture sites).

#### Site packs' health checks

The second half of BRW-AREQ1's site list: every run checks the health check
of each site pack of the installed Extensions and of the bundled Extensions a
person enabled ([Extensions.md § Bundled packs (SP4)](../Extensions.md#bundled-packs-sp4);
a test points a bundled pack's check at its loopback fixtures with the
test-only `AH_TEST_SITE_PACK_REDIRECT`, which a run outside the test harness
refuses) (SITE-AREQ5; the rules, the
owners and what a broken version raises are in
[Extensions.md § Health checks (SP3)](../Extensions.md#health-checks-sp3);
the code is `crates/ah-cli/src/browser_site_pack_health.rs`). `--pack
<extension>/<pack>` (repeatable) runs only those checks; `--site` alone runs
no pack check, `--pack` alone none of the file's sites.

- **Where.** Each pack has its own suite profile,
  `real-sites-pack-<extension>-<pack>` (cut and hashed to fit a profile
  name), whose `siteModes` are `read-only` by default and for every declared
  domain: a health check only reads, whatever mode the pack's terms posture
  would give an agent. A pack whose default mode is `operator-only` is not
  run and is listed in `skipped_packs`.
- **The gate first.** The suite asks the SP1 gate before it loads anything
  (requester `ah browser real-sites (site-pack health check)`). An unsigned
  version no person approved is not run: it is reported `error` /
  `unapproved` with the approval request the gate raised or found, and the
  site gets no request.
- **One attempt** is two `ah browser run-script` children on one fresh
  durable instance: the suite's flow loads `health_check.url` and judges it
  as a start page (`browser_real_sites_flow.js`, `CFG.health = "start"`); the
  pack's script runs on it (`run-script --pack <pack> <script> --instance
<id>`, gate and confinement as in [Site packs](#site-packs)). The page the
  script leaves is judged in that same run, because the run's end sends it
  to `about:blank`: the suite passes the flow with `CFG.health = "after"` as
  `--pack-after <file>` (hidden, refused inside an agent session), and the
  host runs it on the page once the pack's script has ended, however it
  ended, unless the run timed out: in a sandbox of its own, still confined to
  the pack's domains and before the run's teardown. It loads nothing. Its
  result comes back as the run's `site_pack_after` event (`result`, or
  `error`), which the suite reads when the script failed or returned
  `healthy: false`. The instance is stopped after the attempt, as a site's
  is.
- **Outcomes.** `pass`, `challenge`, `block` and `error` as in the table
  above, plus **`broken`**: the site answered with ordinary pages and the
  pack's script failed on them, or the check's page answered `404` or `410`.
  `broken` is never retried; `block` is retried at most `retries` times
  (`[defaults]`, 0-3, default 1) after `retry_delay_ms`, a challenge never.
- **The report** holds one `packs/<id>.json` per check, beside
  `sites/<id>.json`: the pack, its hash, version identity and source
  (`bundled`, `marketplace`, `unsigned`), its owner (`publisher`,
  `workspace` or `unknown`), the profile, outcome and reason, the approval
  request of an unapproved version, what a broken version raised
  (`raised: { kind: "publisher_issue" | "repair_task", id, new, location }`),
  and the attempts with their steps (`start`, `pack`, `after`), as for a
  site: statuses, timings and tokens, never page content; a script's return
  value is not copied into it. The summary has a line per pack. The command
  exits `3` when a site's or a pack's outcome is `error`.

The hermetic tests are `crates/ah-cli/tests/browser_site_pack_health.rs`
(a loopback fixture site whose pages switch between a working catalog, a
changed one, a captcha interstitial and a `403`):
`installed_pack_health_check_scheduled_and_reported`,
`broken_workspace_pack_raises_repair_task`,
`broken_publisher_pack_raises_one_issue`,
`pack_health_check_classifies_challenge_and_block` and
`blocked_pack_site_is_not_retried_past_the_bound`.

#### On a schedule

`ah browser real-sites schedule install --every <DUR>` (a number and `m`,
`h` or `d`, from `1h` to `30d`) installs a per-user recurring run of
`ah browser real-sites`. Agent Harbor's [scheduled tasks](../Scheduled-Tasks.md)
fire an agent task or a delegated agent's inbound message, not a local
command, and the suite refuses to run inside an agent session, so the
schedule is the platform's per-user supervisor:

- macOS: the LaunchAgent
  `~/Library/LaunchAgents/com.agent-harbor.browser-real-sites.plist`
  (`StartInterval`, `RunAtLoad` false), loaded with
  `launchctl bootstrap gui/<uid>`;
- Linux: `~/.config/systemd/user/agent-harbor-browser-real-sites.{service,timer}`
  (`$XDG_CONFIG_HOME` honoured; `OnActiveSec` and `OnUnitActiveSec` of the
  interval, up to ten minutes of jitter), enabled with
  `systemctl --user enable --now`.

The job runs `ah browser real-sites` with no filter, so each run covers the
suite file's sites and every site pack installed at that moment: installing a
pack schedules its health check, removing one takes it out of the schedule, and the units
are never rewritten for it. `schedule status` lists what the next run covers
(`sites`, `pack_checks`) and `pack_checks_scheduled`, which is false while
no schedule is installed: the installed packs' checks are then listed as not
scheduled (they run only when the suite is run by hand).

The job runs the `ah` binary that installed it (or `--ah-bin`) in the
directory `install` ran in (or `--working-dir`), where a development
checkout's Electron host is found, with `AH_HOME`,
`AH_USER_CONFIG_LOCATION`, `XDG_CONFIG_HOME`, `AGENT_BROWSER_PROFILES_DIR`,
`AH_ELECTRON_PATH`, `AH_DAEMON_DB_PATH` (where a pack check's approval
requests and repair tasks go) and `PATH` carried over when set; its output goes to
`browser-real-sites/schedule.log` in the suite's data directory. Installing
replaces an earlier schedule, never runs the suite at once, and never touches
the suite file. A replaced systemd timer is restarted, so it re-arms with the
new interval; a replaced LaunchAgent's `launchctl bootstrap` is retried with
a bounded backoff while it fails with `EIO` (5) right after the `bootout` of
the old job. When the new schedule still cannot be loaded, the previous
unit files are written back and loaded again, and `install` fails saying
whether that worked, so a failed replacement never leaves the operator
without the schedule they had; it is refused under CI and inside an agent session, as the
suite is. Nothing installs it by default. `schedule remove` unloads and
deletes it; `schedule status [--json]` shows whether it is installed, its
interval and whether the supervisor has it loaded.

With `_AH_TEST_HOME` set (tests), the unit files go to that home and the
supervisor tool is not run unless `AH_REAL_SITES_SCHEDULER_TOOL` names a
stand-in, so a test never loads anything into the real launchd or systemd.

### Profile resolution semantics

The CLI resolves `--profile NAME` exactly as documented in [Agent-Browser-Profiles › Profile Naming and Resolution](../Agent-Browsers/Agent-Browser-Profiles.md#profile-naming-and-resolution):

1. `AGENT_BROWSER_PROFILES_DIR` if set, otherwise the OS-standard base directory.
2. `<base>/<name>/metadata.json` must exist and parse as schema v1.
3. The Electron host receives an absolute `userDataDir` of `<base>/<name>/browsers/chromium`; the directory is created on first use to match `ah browser-profiles login`.

When `--service` is set without `--profile`, the CLI picks the first profile whose `metadata.json#sites` contains the canonical host for that service. If multiple profiles match, the CLI errors and lists the candidates — mirroring [Agent-Browser-Profiles › Motivation](../Agent-Browsers/Agent-Browser-Profiles.md#motivation).

Concurrency is governed by [Automation-Session-Lifecycle § Concurrency, locking, and stale cleanup](../Automation-Session-Lifecycle.md#concurrency-locking-and-stale-cleanup): the `.ah-browser.lock` is held by the _instance_, not by a single CLI invocation, so sequential commands targeting the same instance compose freely, but two distinct instances for the same profile are rejected.

### Output schema

All subcommands accept `--json` and produce the same envelope:

```json
{
  "command": "run-script",
  "profile": "claude",
  "service": "claude",
  "instance_id": "b-7k2",
  "instance_created": true,
  "status": "ok",
  "exit_code": 0,
  "started_at": "2026-06-01T10:11:12Z",
  "finished_at": "2026-06-01T10:11:18Z",
  "wall_ms": 6042,
  "result": {
    /* subcommand-specific payload */
  },
  "artifacts": [
    { "name": "screenshot-1", "path": "screenshot-1.png", "mime": "image/png", "bytes": 124356 }
  ],
  "events": [
    { "type": "console", "level": "log", "text": "…", "ts_ms": 412 },
    { "type": "pageerror", "text": "…", "ts_ms": 528 }
  ],
  "warnings": []
}
```

`result.payload` is subcommand-specific:

- `doctor` → `{ "checks": [{ "name": "electron", "status": "ok", "details": "…" }, …] }`.
- `run-script` → the JSON-serialized return value of the user script, or `null` if the script did not return a value.
- `screenshot` → `{ "path": "<output>", "width": …, "height": …, "full_page": bool }`.
- `dom` → `{ "kind": "accessibility" | "html", "path": "<output|null>", "bytes": … }`.
- `eval` → `{ "value": <serialized>, "kind": "json" | "string" }`.
- `network` → `{ "entries": NetworkEntry[], "duration_ms": …, "truncated": bool }`.

The `artifacts[]` paths are relative to `--output-dir` (`run-script`) or to the CWD (other subcommands). The CLI never overwrites an existing file when the user supplied `--output` without `--force`. `instance_created` is `true` when this invocation spawned the instance (whether via `--new` or implicit creation), `false` when it reused an existing one. For `instance new`, the envelope's `result.payload` mirrors the record returned by `instance info`.

### Sandboxing and safety

A `run-script` script (and the scripts behind `screenshot`, `dom`, `eval` and
`network`) runs in a **sandboxed renderer process of its own**, not in the
Electron host's Node.js process and not in the page. For each run the host
opens a fresh hidden window with Chromium's sandbox on, context isolation on,
no Node.js integration and no preload, on an in-memory session reserved for
scripts, and destroys it when the run ends (returned, threw, timed out or
killed). The script's realm holds only web-platform built-ins and the four
globals the host defines there: `browser`, `ah`, `console` and a small
`Buffer` (a `Uint8Array` with `alloc`, `from`, `concat`, `isBuffer`,
`byteLength` and `toString` for `utf8`, `base64` and `hex`). These are stubs
created inside the sandbox; no object, function, prototype or error of the
host process is ever placed in it. So the script has no `process`, `require`
or `module`, and no host constructor to reach them through
(`Buffer.constructor`, a method's `.constructor`, a prototype walk, a thrown
error, a promise or its value, `this` in a callback).

- **What crosses.** Each `browser.*` / `ah.*` call is sent to the host as JSON
  (a function passed to `evaluate` or `evaluatePopup` as its source text),
  checked against the fixed list of methods above, and answered with JSON
  that the stub turns back into a value or an `Error` (`code`, `message`,
  `refusal`, `cause`) of the script's own realm. A message the host cannot
  parse ends the run with `INTERNAL`; a method outside the list is refused
  with `INVALID_ARGUMENT`. The script's return value must be
  JSON-serializable (`EVAL_ERROR` otherwise).
- **No network of its own.** The scripts' session cancels every request and
  denies every permission, the page has a `connect-src 'none'` policy, and
  the window cannot navigate or open windows. WebRTC, which neither governs,
  is held to the window's `disable_non_proxied_udp` policy (no UDP) and to the
  session's proxy, a dead end, so its ICE (STUN, TURN over TCP) reaches
  nothing either. `fetch`, `WebSocket` or
  `XMLHttpRequest` in the script reach nothing, so it cannot talk to the
  local daemon, a remote view or any site directly. Network access is the
  page's, through `browser.goto`, `browser.fetch` and the page itself, under
  the profile's [site modes](#site-modes).
- **What the methods still give.** The boundary narrows the script to the
  `browser.*` and `ah.*` methods; it does not make them harmless.
  `browser.evaluate` runs code in the page (itself a sandboxed renderer with
  no Node.js), with the page's cookies and origin. `browser.cookies` reads
  the profile's cookies. `browser.setInputFiles` is a deliberate **file-read
  capability**: the host reads the absolute paths it is given (any regular
  file the host process's user can read, up to 50 MiB per call) and puts
  their bytes in the page, where `browser.evaluate` can read them back. An
  agent that may not read a file must not be given `ah browser` outside its
  own sandbox, which decides what the host process can read
  ([Sensitive-Data-Sources § Session availability](../Sensitive-Data-Sources.md#session-availability-three-conditions-all-required), "The sandbox removes every other path").
  Inside an agent session the host is the daemon's, outside the session's
  sandbox, so it refuses `browser.setInputFiles` (`FILE_INPUT_REFUSED`)
  ([From inside a sandbox](#handing-the-page-to-a-person)).
- **Using the profile's login is not exporting it.** A script gets no more
  of the profile's credentials than the page's own JavaScript can read, so a
  grant to use a profile is not a grant to carry its login elsewhere.
  `browser.cookies` lists an `httpOnly` cookie without its value.
  `browser.network` withholds the values of the request headers `Cookie`,
  `Authorization` and `Proxy-Authorization` and of the response header
  `Set-Cookie` (each is listed with the value `"[withheld]"`). `browser.fetch`
  answers with the headers a page's `fetch` sees, which never include
  `Set-Cookie`. What the page itself can read (a cookie without `httpOnly`, a
  token in its storage or in a response body) the script can read through
  `browser.evaluate` and return, so a profile for a site that keeps its
  login in page storage grants that login. A site pack's confinement to its
  domains applies on top of this rule. An agent that may use a login but must
  not script the page gets a restricted session instead
  ([Restricted-Sessions-and-Credential-Isolation.md](../Restricted-Sessions-and-Credential-Isolation.md)).
- **Why a separate process.** Node.js documents that `node:vm` "is not a
  security mechanism" (<https://nodejs.org/api/vm.html>); a script that ran in
  `node:vm` beside host objects reached the host's `process` through any
  injected function's `constructor`. A sandboxed renderer is a process
  boundary that Chromium's sandbox confines
  (<https://www.electronjs.org/docs/latest/tutorial/sandbox>). `ShadowRealm` is
  not shipped in the Electron this host pins, and a `utilityProcess` is a full
  Node.js process.
- **Test backends.** `AH_BROWSER_SCRIPT_BACKEND=local|playwright` (test
  fixtures only) do not run scripts in this sandbox.

This matches [Computer-Use › Capability Discovery](../Computer-Use/Computer-Use.md#capability-discovery) for `ah desktop`.

The Electron host enforces a per-invocation maximum:

- Up to **5 MiB** total artifact output (configurable later; v1 hard-caps).
- Up to **256 MiB** memory; the host SIGTERMs itself on OOM and the CLI exits with status 137.
- A single open page; v1 does not allow multi-tab automation. Use the per-service automations when more is needed.

### Site modes

The profile's `siteModes` block
([Agent-Browser-Profiles § Site modes](../Agent-Browsers/Agent-Browser-Profiles.md#site-modes)
defines the format and the matching rules) gives each site a mode, BRW-AREQ3:
`agent`, `read-only` or `operator-only`. The modes bind every agent-driven use
of the profile, `ah browser` and every other command that drives the
profile's pages; they do not restrict the person's own use of the profile
(`operator-only` means the person may use the site and an agent may not).

- **Which paths are bound.** A path is agent-driven when an agent, a
  playbook or Agent Harbor itself decides what the browser loads or does;
  it is person-driven when the person drives the window.

  | Path                                                                                                                                                  | Driven by | Enforcement                                                                                                                                                                                                                      |
  | ----------------------------------------------------------------------------------------------------------------------------------------------------- | --------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
  | `ah browser` (every per-page command, `run-script`, the collectors built on it)                                                                       | agent     | full, in the Electron host (below)                                                                                                                                                                                               |
  | `ah ask` on the Electron browser (`submitResearchBrief`), provider automations (`startSession`)                                                       | agent     | full, in the Electron host                                                                                                                                                                                                       |
  | sign-in checks (`verifyLoginStatus`), `ah threads` (`listThreads`, `getThread`)                                                                       | agent     | full, in the Electron host                                                                                                                                                                                                       |
  | the chat-history backfill (`listConversationEnvelopes`, `fetchConversations`)                                                                         | agent     | full, in the Electron host                                                                                                                                                                                                       |
  | the `awaitLogin` handoff's re-verify of the automation profile after the person signed in                                                             | agent     | full, in the Electron host                                                                                                                                                                                                       |
  | `ah ask --browser chromium` and the sign-in check on that engine, the browser voice turn (`--browser-profile`, or a `--profile-dir` inside a profile) | agent     | refused: the real Chromium they launch cannot enforce the modes, so a profile that restricts any site is not driven (`SITE_MODE_REFUSED`, `reason: "engine-cannot-enforce"`), as the `local` and `playwright` backends refuse it |
  | the forwarding-setup window with `--browser-profile` (`setupBrowserOpen`)                                                                             | agent     | the playbook only loads its settings origins and only acts on its settings and dialog origins; the session is refused unless each of them and the start URL is an `agent` site (`read-only` too, because the playbook writes)    |
  | the `awaitLogin` sign-in window                                                                                                                       | person    | none: the person signs in, possibly through sites agents may not use                                                                                                                                                             |
  | `ah browser real-sites sign-in` while its handoff waits on the person                                                                                 | person    | the site's own `read-only` entry counts as `agent` for the run's own windows only, in memory ([Consoles](#the-real-site-suite)); everything else is bound                                                                        |
  | `ah browser-profiles login` (a system Chromium the person drives), the person's own browsing of the profile                                           | person    | none                                                                                                                                                                                                                             |

  In the forwarding-setup window the person also signs in; pages the person
  reaches there are the person's and are not restricted. ☐ Planned: the
  `email-forwarding-setup` entry of an earlier setup counts as `agent`, in memory,
  for the forwarding-setup window only.

- **Where.** One choke point: every Electron window the automation host opens
  on an Agent Browser Profile is opened by one function
  (`openBrowserAutomationInstance` in `electron-app/src/main/automation-rpc.ts`),
  which reads the policy from the profile's own `metadata.json` before
  anything is primed or loaded and binds the instance to it. A caller cannot
  open a profile's pages without its modes, and a new path is bound unless it
  declares that the person drives the window. `ah browser` also sends the
  normalized block with `sessionOpen` (`options.siteModes`); it must match the
  profile's, or the request is refused. The host decides every request of the
  profile's Electron session in `webRequest.onBeforeRequest`, before the
  request leaves the browser, by the instance whose window or popup sent it
  (a person-driven window on the same session is not restricted; a request no
  window owns, such as a service worker's, is decided by the policy of the
  session's agent-driven instance). That covers every way an agent can reach
  a site: `browser.goto` and the `--url` of the convenience commands, clicked
  links and submit buttons, redirects (each hop is decided), script-driven
  navigation, `window.open` popups, subresources, the page's own
  `fetch`/XHR/beacons, WebSockets and `browser.fetch`. `browser.goto`,
  `browser.fetch` and the start URL are also checked before any request is
  made, so a refused site is never contacted. `browser.fetch` is checked
  against the init the page sends: the host copies the script's `init` into
  a null-prototype object of the known `RequestInit` members (`method`,
  `headers`, `body`, `mode`, `credentials`, `cache`, `redirect`, `referrer`,
  `referrerPolicy`, `integrity`, `keepalive`), each of its type, and hands it
  to the page as JSON data, never as object-literal source, so a key such as
  `"__proto__"` cannot change the method the page sends. Any other member, or
  a value of the wrong type, rejects with `INVALID_ARGUMENT` before anything
  is sent; a method-override header (`X-HTTP-Method-Override`,
  `X-HTTP-Method`, `X-Method-Override`) is checked as the method it names
  (`electron-app/src/main/browser-automation/page-fetch.ts`). A navigation of any frame,
  each of its redirects and a `window.open` popup are also refused before
  they start (Electron's `will-frame-navigate`, `will-redirect` and window-open
  handler), because a service worker the site registered in the persistent
  profile would otherwise answer them without a request reaching the network
  layer. A popup's window is built by the window-open handler itself
  (`createWindow`), which installs the popup's navigation gate before control
  returns to Chromium, so page script that opens `about:blank` and points the
  popup at a refused site in the same step is refused too. A navigation that
  commits on a refused site anyway is recorded as a refusal and its frame is
  sent back to `about:blank`.
- **Side channels.** A page cannot reach a site the modes refuse without a
  request (`electron-app/src/main/browser-automation/side-channels.ts`):
  - _WebRTC._ Every webContents of the automation host has the WebRTC IP
    handling policy `disable_non_proxied_udp`, a renderer preference that
    holds in every frame and realm of the page (a fresh iframe's global
    included): ICE sends no UDP at all, so no STUN, no TURN over UDP and no
    UDP to a peer. A peer connection's TCP (TURN over TCP or TLS, ICE-TCP)
    goes through the session's proxy as a `CONNECT` tunnel, which Chromium
    builds exactly as it does a page's HTTPS. When the profile restricts any
    site, or a site pack runs, the session has a proxy for that even outside
    an agent session: its HTTPS goes through the host's own proxy, which
    reaches what the machine reaches but opens a tunnel only to a host and
    port one of the session's own web requests, already admitted by the
    modes, named within the last two minutes. A peer connection makes no web
    request, so its TCP reaches no host and port the page could not already
    reach with a request; only one such a request named moments before. The
    daemon's browser host applies the same tunnel check to its egress proxy.
    Pages keep `RTCPeerConnection`: it gathers host candidates only.
  - _A site pack's run._ A ticket belongs to the session, not to a page, so
    while a pack's script runs the session belongs to the run alone: the
    host refuses the run (`PROFILE_BUSY`) while another instance, agent- or
    person-driven, is open on the profile's session, and refuses to open an
    instance on it (`PROFILE_BUSY`) until the run ends. No request the pack
    does not decide can then issue a ticket. The proxy also opens a tunnel
    only to a host inside the pack's declared domains for the run, ticket or
    not. So a pack's page reaches, by WebRTC as by a request, only its
    declared domains.
  - _Limits._ Outside a pack's run, a ticket belongs to the session, not to
    a page: while another instance shares the profile's session, a host and
    port one of its admitted requests named is open to a tunnel for two
    minutes, whatever the modes of the page that opens it (such a tunnel
    carries no cookie of the site). A connection Chromium opens for the
    session without a web request (a speculative preconnect, or a background
    service routed through the session) is refused at the proxy;
    agent-driven pages do not depend on any.
  - _DNS prefetch._ The automation host runs Chromium with Blink's
    `dnsPrefetchingEnabled` setting off (`--blink-settings`), so neither
    `<link rel=dns-prefetch>` nor a link's implicit prefetch resolves a
    name.
  - _Preconnect._ `<link rel=preconnect>` only emits the session's
    `preconnect` event, which the host never acts on; no socket is opened.

  A profile whose modes restrict nothing keeps direct connections; its
  pages' WebRTC still sends no UDP.

- **What is refused.** `operator-only`: every request to the site.
  `read-only`: every request whose method is not safe (RFC 9110 §9.2.1), such
  as a `POST` form submission or a `POST` fetch, and every WebSocket
  (`ws:`/`wss:`): its handshake is a `GET`, but any message sent over the
  socket can write. A search form submitted with `GET` is a read and is
  allowed.
- **How the script learns it.** `browser.goto` and `browser.fetch` reject with
  `SITE_MODE_REFUSED`. A refused top-level navigation that the script did not
  start with `goto` (a clicked link or submit button, a redirect, page script)
  makes the `browser.*` call during or after which it happened reject with
  `SITE_MODE_REFUSED`; if the script returns first, the run ends with that
  error (exit `1`, `error.code: "SITE_MODE_REFUSED"`, `error.refusal` in the
  envelope). Refused subresources and page-initiated requests fail inside the
  page as network errors and do not fail the run. Every refusal is recorded in
  `events[]` as `{ "type": "site_mode_refused", "url": …, "text": … }`.
- **How the other paths report it.** A host method whose page the modes
  refuse before it opens answers JSON-RPC error `-32008` with
  `data: { "code": "SITE_MODE_REFUSED", "refusal": { url, method, mode, site, host } }`
  (or `reason: "engine-cannot-enforce"`), and a message starting
  `SITE_MODE_REFUSED:`, which the command prints.
- **Failing closed.** A malformed `siteModes` block refuses the profile on
  every agent-driven path: `ah browser` (`instance new`, `doctor`'s
  `profile_metadata` check and every per-page command) and every request the
  CLI sends the automation host for that profile name the bad entry before
  anything is launched, and the host refuses it again when it reads the
  block. A host that does not confirm it enforces the modes (`sessionOpen`
  answers `{ "instance_id": …, "site_modes_enforced": true }` when the
  profile restricts a site) is not driven by `ah browser`. The local and
  Playwright test backends (`AH_BROWSER_SCRIPT_BACKEND`) do not enforce site
  modes and refuse a profile that restricts any site with `PROFILE_NOT_READY`.

### Site packs

How `ah browser` runs a site pack's scripts
([Extensions.md § Site packs](../Extensions.md#site-packs-site-areq1site-areq6),
SITE-AREQ3). The format, the trust gate (signed or approved by a person for
that exact version) and the approval request are specified there; this
section is the browser's half.

- **The gate comes first.** `ah browser run-script --pack PACK SCRIPT` finds
  the pack, checks that it is signed or that a person approved its exact
  version, and refuses the run otherwise (`SITE_PACK_UNAPPROVED`, naming the
  approval request it raised or found; `SITE_PACK_DISABLED` for a bundled pack
  whose Extension no person has enabled; `SITE_PACK_INVALID` for an unknown
  pack or script), before any instance is created or Electron started. The
  script that runs is the pack's own bytes, those its version hash covers.
  Inside an agent session the daemon's browser host runs the gate on its own
  store and database (`POST /api/v1/browser-runs` with `site_pack: { pack,
script }` and an empty `script`).
- **Confinement in the host.** The run's `sessionEvalScript` carries
  `options.sitePack: { name, domains, defaultMode }`. For the run's duration
  the Electron host decides the instance's requests and checks by the pack's
  policy (`sitePackPolicy` in
  `electron-app/src/main/browser-automation/site-modes.ts`): the profile's
  site modes confined to the declared domains, every other host
  `operator-only`. It is enforced at every point the profile's modes are
  ([Site modes](#site-modes)): `webRequest.onBeforeRequest` for every request
  of the session, each redirect hop and WebSocket included (a request no
  window owns, such as a service worker's, is decided by the running pack's
  policy even when another agent-driven instance shares the profile), the
  navigation gate of every
  window and popup (installed on every agent-driven window, whatever the
  profile's modes, so a pack can be confined on a profile that restricts
  nothing), the window-open handler, and the `browser.goto`/`browser.fetch`
  pre-checks, so a refused host receives no connection. A page has no side
  channel past it either ([Site modes › Side channels](#site-modes)): its
  WebRTC sends no UDP, and from the start of the run the session's HTTPS goes
  through the host's proxy, which forgets every tunnel admitted before the
  run, opens none a web request of the run did not ask for, and opens none
  to a host outside the pack's domains, so a peer connection's TCP reaches
  no host outside them. The run has the profile's session to itself: it is
  refused (`PROFILE_BUSY`) while another instance is open on the session,
  and no instance opens on the session (`PROFILE_BUSY`) until it ends. When
  the run ends, however it ends, the host first ends what the run left
  running: every page and popup of the session is sent to `about:blank`
  (popups are closed), which stops the page's timers, workers and pending
  requests, and every service worker registered during the run is
  unregistered (Electron cannot unregister one registration, so the service
  workers of each origin inside the pack's domains that the run reached are
  cleared). Only then is the policy cleared. The run's timeout covers its
  setup and this teardown, so a hung page cannot keep the profile held: a
  page that has not reached `about:blank` within 1.5 s has its window
  destroyed instead (a durable instance reopens it blank on the next
  command), and no unload handler of the page can keep it.
- **What else the run sees.** Before the script runs, a page or popup an
  earlier command left on a host outside the pack's domains is sent to
  `about:blank` (popups are closed). During the run `browser.cookies()` and
  `browser.network()` answer only for the pack's domains.
- **How a refusal looks.** As a site-mode refusal (`SITE_MODE_REFUSED`), whose
  `refusal` carries `reason: "outside-pack-domains"` and `pack`, and an
  `events[]` entry `{ "type": "site_mode_refused", "url", "text", "reason":
"outside-pack-domains", "pack" }`. A refusal of a declared domain by the
  operator's own modes has no `reason`.
- **Audit.** After the run, `ah browser` (or the daemon's browser host)
  appends one `domain_refused` record per such event to the site-pack audit
  log (`<Extensions store>/site-pack-audit.jsonl`) and to the `ah_audit`
  tracing target, beside the gate's own decisions.
- **Engines that cannot confine.** The local and Playwright test backends
  (`AH_BROWSER_SCRIPT_BACKEND`) and guest VMs (`--os`) refuse a pack run
  (`SITE_MODE_REFUSED`, `reason: "engine-cannot-enforce"`).
- **Durable instances.** A pack's run on a durable instance carries the same
  option through the instance's host. The confinement belongs to the run, not
  to the instance: the next command that is not a pack's run starts on
  `about:blank` and follows the profile's modes again.

### Integration with the rest of the platform

- **Credentials Management.** The usage-limit collector described in [Credentials-Management › Known Gaps](../Credentials-Management.md#known-gaps) calls `ah browser run-script` (or its in-process equivalent through the same Electron RPC) to read the per-service usage page and persist the result into `HealthTelemetry::rate_limits`. The collector ships its own scripts under `electron-app/src/main/browser-automation/adapters/<service>/usage.ts`; the `--service` shortcut on `ah browser` maps to those scripts so operators can re-run them by hand.
- **Health command.** `ah health` calls `ah browser doctor --profile <each>` for every configured profile that has at least one site registered in its metadata. Failures are reported but not fatal — a missing profile does not block other health checks.
- **Agent skill files.** A future skill file (`Skills/Browser-Automation.md`, parallel to `Skills/Desktop-Automation.md`) will teach agents to prefer `browser.dom({ accessibility: true })` over `screenshot()`, and to scope work to a single page per invocation. The skill file is out of scope for this spec.
- **Recording.** `ah browser` does not record video in v1. When recording is needed (e.g. capturing a Cloudflare challenge for debugging), use `ah desktop` to grab the screen of the host that ran the `ah browser` invocation, or attach via the CDP screencast surface from [README › User Intervention](README.md#user-intervention--remote-display).

### Open questions (tracked for v2+)

The following are intentionally out of scope for v1 but are listed here so they are not forgotten:

1. **Executor targeting.** `--executor`/`--os`, mirroring `ah desktop`. Needs the same fleet plumbing.
2. **MCP surface.** A `browser_*` MCP tool family (parallel to `desktop_*`) for agent-driven use, with the same Tier-1/Tier-2/Tier-3 split. The instance ID would be exposed as a session-like parameter so multi-step agent flows reuse the same Chromium.
3. **Multi-tab automation inside one instance.** v1 binds one open page per instance, which is sufficient for the usage-collector and ad-hoc scraping. Multi-tab requires a `browser.tab(...)` API surface and is left for a later spec.
4. **Window-length signal for the credentials policy.** Whatever the usage-page scrape returns must be reconciled with the rolling-window length that `SelectionStrategy::Auto` cannot currently infer (see [Credentials-Management › Known Gaps](../Credentials-Management.md#known-gaps)).

Items that touch the shared lifecycle (cross-reboot persistence, co-ownership, profile-pinned resolution) live in [Automation-Session-Lifecycle § Future expansion](../Automation-Session-Lifecycle.md#future-expansion-out-of-scope-here) and apply to both commands.
