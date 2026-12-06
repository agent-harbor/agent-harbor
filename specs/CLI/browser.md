# AH CLI: Browser Automation and Profiles

[← Back to CLI Overview](README.md)

---

## Browser Automation & Profiles (`ah browser`, `ah browser-profiles`)

Commands for managing agent browser profiles, cookie stores, and driving browser automation tasks.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines terminal arguments, options, and streaming outputs. For browser sandboxing, automation protocols, and profile isolation, see the authoritative domain specifications:

- [Browser-Automation/README.md](../Browser-Automation/README.md)
- [Agent-Browsers/Agent-Browser-Profiles.md](../Agent-Browsers/Agent-Browser-Profiles.md)

### ah browser

```text
ah browser [OPTIONS] <COMMAND> [ARGS...]

DESCRIPTION
  Drive headless or headed browser automation tasks from the command line.

OPTIONS
  --profile <NAME>             Browser profile to use (default: "default")
  --headless                   Run browser in headless mode (default: true)
  --no-headless                Run with visible browser window
  --screenshot <PATH>          Capture screenshot on completion or error
  --timeout <SECONDS>          Execution timeout in seconds
```

#### ah browser handoffs

```text
ah browser handoffs list   [--site HOST] [--since TIME] [--limit N] [--json]
ah browser handoffs export [--format json|csv] [--site HOST] [--since TIME]
                           [--limit N] [--output FILE]

DESCRIPTION
  The pages scripts handed to a person (`ah.requestHumanAttention`) and their
  measurements: when the challenge was raised, when the person took over,
  their minutes on it, and whether the flow then completed. Read from the
  handoff requests in the local daemon's notification store.

OPTIONS
  --site <HOST>      Only handoffs on this site
  --since <TIME>     Only handoffs raised at or after this RFC 3339 time
  --limit <N>        Read at most the N most recent requests (default 1000)
  --json             (list) Print the records as a JSON array
  --format <FORMAT>  (export) json (default: per-site totals and the records)
                     or csv (one row per handoff)
  --output <FILE>    (export) Write to FILE instead of stdout
```

The record fields and the export shape are specified in
[Browser-Command.md § Handing the page to a person](../Browser-Automation/Browser-Command.md#handing-the-page-to-a-person).

A script's `ah.solveCaptcha(opts)` hands a captcha to the configured solver
provider (`[captcha-solver]`, none by default) only for an agent session that
holds the captcha capability, on a site in mode `agent`, while the
organization's and the user's monthly caps have room; otherwise it hands the page to the person as
`ah.requestHumanAttention` does, and those handoffs are listed here too. See
[Browser-Command.md § Solving a captcha](../Browser-Automation/Browser-Command.md#solving-a-captcha).

#### ah browser real-sites

```text
ah browser real-sites [--site ID]... [--output-dir DIR] [--capture-dir DIR] [--json]
ah browser real-sites schedule install --every <DUR> [--ah-bin PATH] [--working-dir DIR]
ah browser real-sites schedule remove
ah browser real-sites schedule status [--json]
ah browser real-sites sign-in --site ID [--timeout SECS] [--json]
just browser-real-sites [ARGS...]

DESCRIPTION
  The live real-site suite (BRW-AREQ1): a read-only flow (start page, a GET
  search, N result pages) against each site of the operator's suite file,
  each site classified pass, challenge or block, with a per-site report that
  holds statuses, timings, booleans and counts but no page content. Each
  result page that is a listing (the site's selectors, schema.org
  Product/Offer markup, or its listing-link pattern) is captured (a
  screenshot and a snapshot of its title, URL, price and availability text)
  into a private, owner-only capture directory; the report records only
  whether its price and availability were readable. A pass needs one
  listing with both. Opt-in; never run in CI: refused when CI or
  GITHUB_ACTIONS is set, and inside an agent session.

  `schedule install` installs a per-user recurring run (a launchd
  LaunchAgent on macOS, a systemd user timer on Linux) every DUR (1h to 30d,
  e.g. 6h or 1d); nothing is scheduled unless it is installed, and install
  is refused under CI and in an agent session. `remove` unloads and deletes
  it; `status` shows whether it is installed and loaded.

  `sign-in` hands a site's `sign_in_url` to the person (an inbox request
  with a remote view, as `ah.requestHumanAttention`) on the site's suite
  profile, once, for a hosting console; the suite never signs in and reports
  a site that sends it to a sign-in page as error `sign_in_required`. Only
  the person's form on that page may post to the site, and only while the
  page waits on them: the run's own browser widens the site in memory, and
  the profile's modes on disk stay as configured, so every other
  `ah browser` command on the profile is held to them throughout. The
  person has the run's --timeout less 30 s (default 1800 s, at most 3600 s,
  so they may come to it later); as soon as the request is raised, stderr
  says where it is: the inbox request's id and until when it is open, `ah
  inbox list --kind browser_handoff`, the daemon's route to the view (the
  inbox's Open: with a running daemon the sign-in registers with it, under
  the person's connection-bound UI credential, so the daemon serves the
  view), and the remote view's loopback address (on this machine; from
  another, forward its port). After the person's
  turn the sign-in loads the site's `start_url` (a GET) and judges it by
  the suite's own rules: exit 0 only when it opens on its own host, without
  a redirect to a sign-in page or a challenge page. Otherwise it prints
  "not signed in" with a reason (`still_on_sign_in`, `interstitial`,
  `left_the_start_page`, `start_page_failed`, `declined`, `timeout`) and
  exits 1; where the person pressed Done does not count. For
  `left_the_start_page` the error names the host the start page opened on
  and says to set start_url to a page of the console's own host.

  The site list is read from browser-real-sites.toml in the user's
  configuration only: $AH_HOME/ when AH_HOME is set, else the directory of
  the user configuration file, else $XDG_CONFIG_HOME/agent-harbor/ (or
  ~/.config/agent-harbor/). There is no repository default; a missing file is
  an error naming the paths looked at.

OPTIONS
  --site <ID>          Only this site of the suite file (repeatable)
  --output-dir <DIR>   Report directory (default: $AH_HOME/browser-real-sites/
                       reports/<time>/, or <local data dir>/agent-harbor/
                       browser-real-sites/reports/<time>/)
  --capture-dir <DIR>  Private capture directory (default: beside the reports,
                       .../browser-real-sites/captures/<time>/); refused inside
                       a git work tree or inside the report directory
  --json               Print the report as JSON instead of the summary
                       (sign-in: `{"site", "signed_in", "reason", "hint"}`)
  --timeout <SECS>     sign-in only: how long its run may take, 60-3600
                       (default 1800); the person has this less 30 s

EXIT STATUS
  0  every site was classified (a challenge or a block is a valid outcome)
  3  a site's outcome is error (the report is still written)
  1  refused (CI, agent session, no suite file, an invalid file); sign-in:
     the site is not signed in
```

The file format, the flow, the classification rules and the report are
specified in
[Browser-Command.md § The real-site suite](../Browser-Automation/Browser-Command.md#the-real-site-suite).

### ah browser-profiles

```text
ah browser-profiles [--json] <SUBCOMMAND>

DESCRIPTION
  Manage agent browser profiles — persistent browser data directories used by
  `ah ask`, `ah research`, and `ah agent ask-expert` for headless browser
  automation with pre-authenticated sessions.

GLOBAL OPTIONS
  --json                       Emit machine-readable JSON for any subcommand output.
```

#### ah browser-profiles list

```text
ah browser-profiles list [--json]

DESCRIPTION
  List all agent browser profiles with their active AI service cookies and creation date.
```

#### ah browser-profiles show

```text
ah browser-profiles show <NAME> [--json]

DESCRIPTION
  Show detailed info about a profile including per-service cookie verification
  status (ChatGPT, Claude, Gemini, Grok).

ARGUMENTS
  NAME                         Profile name (default: "default")
```

#### ah browser-profiles create

```text
ah browser-profiles create <NAME> [--import-from <BROWSER:PROFILE>]

DESCRIPTION
  Create a new empty browser profile with metadata. Optionally import cookies
  from an installed browser in the same step.

ARGUMENTS
  NAME                         Profile name: matches ^[a-z0-9][a-z0-9-_@.]{0,62}$ with no
                               "..", so an email address (alice@example.com) is a valid
                               name. Every command that takes a profile name accepts the
                               same grammar (Agent-Browser-Profiles.md § Profile Naming).

OPTIONS
  --import-from <BROWSER:PROFILE>   Import cookies from an installed browser
                                     (e.g. "Chrome:Default", "Firefox:default-release")
```

#### ah browser-profiles delete

```text
ah browser-profiles delete <NAME> [--force]

DESCRIPTION
  Delete a browser profile and all its browser data.

ARGUMENTS
  NAME                         Profile name

OPTIONS
  --force, -f                  Skip confirmation prompt
```

#### ah browser-profiles login

```text
ah browser-profiles login [--profile <NAME>] [--url <URL>] [--services <LIST>]

DESCRIPTION
  Open a visible (non-headless) Chromium browser window using the specified
  agent profile's user data directory. The user logs in to AI services
  interactively; cookies are persisted directly in the profile.

  This is the generic manual login/debugging command. It opens Chromium with
  the selected profile and waits for the browser process to exit, then reports
  which known services have cookies in that profile.

  On Linux, if no usable local display is present, AH first launches a nested
  compositor so the browser can render on a headless host. Unlike
  `ah desktop login-session`, this command raises no login request, does not
  auto-exit when login is detected, and does not carry the session into the
  automation profile. Use `ah desktop login-session` for the managed
  interactive-login flow ([Interactive-Login-Requests.md](../Interactive-Login-Requests.md)):
  a system Chromium surface for every provider, then the verified carry.

OPTIONS
  --profile <NAME>             Target agent profile (default: "default")
  --url <URL>                  Open a specific URL instead of the default start page
  --services <LIST>            Open login pages for specific services (comma-separated:
                               chatgpt, claude, gemini, grok)
```

#### ah browser-profiles import-cookies

```text
ah browser-profiles import-cookies [--profile <NAME>] [--from <BROWSER:PROFILE>]
    [--services <LIST>] [--dry-run]

DESCRIPTION
  Import (or re-sync) AI service cookies from an installed system browser into
  an agent profile. When run without --from, enters interactive mode: discovers
  browsers with AI cookies and prompts for selection.

  This is a manual utility. It does not use the newer managed login-acquisition
  survey/import pipeline added for Linux M6 and macOS M8. In particular, it skips
  Safari entirely and does not implement the fail-closed Full Disk Access handling
  from the managed macOS workflow.

  Every import records its source as `sourceBrowserProfile` (browser, source
  profile name and directory, browser family, this device's host name, import
  time) in the target profile's metadata.json, so `ah chat-history backfill`
  can tell a stale copy from a signed-out account and print the command that
  refreshes it (Encrypted-Chat-History-Database.md §6.5).

OPTIONS
  --profile <NAME>             Target agent profile (default: "default")
  --from <BROWSER:PROFILE>     Source browser and profile (e.g. "Chrome:Default")
  --services <LIST>            Only import cookies for specific services
  --dry-run                    Show what would be imported without writing

EXAMPLES
  ah browser-profiles import-cookies
  ah browser-profiles import-cookies --from "Chrome:Default" --profile work
  ah browser-profiles import-cookies --services chatgpt,claude
```

#### ah browser-profiles copy-cookies

```text
ah browser-profiles copy-cookies --from <PROFILE> --to <PROFILE>
    [--services <LIST>] [--dry-run]

DESCRIPTION
  Copy AI service cookies between two agent profiles. Both source and target
  use Chromium storage.

OPTIONS
  --from <PROFILE>             Source agent profile name
  --to <PROFILE>               Target agent profile name
  --services <LIST>            Only copy cookies for specific services
  --dry-run                    Show what would be copied without writing
```

#### ah browser-profiles discover

```text
ah browser-profiles discover [--json]

DESCRIPTION
  Discover installed system browsers and show which profiles have AI service
  cookies (ChatGPT, Claude, Gemini, Grok). Useful for debugging before running
  import-cookies.

  This discovery command reports Chromium-family and Firefox profiles. It does
  not surface Safari's Full-Disk-Access-gated status, and it is not the same
  browser-survey path used by the managed login-acquisition workflow in
  Linux M6/macOS M8.
```

---

[← Back to CLI Overview](README.md)
