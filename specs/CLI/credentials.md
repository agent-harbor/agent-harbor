<!-- cspell:ignore credstatus underutilization quickbooks xero hubspot bitwarden -->

# AH CLI: Credential Management

[← Back to CLI Overview](README.md)

---

## Credential Management (`ah credentials ...`)

Commands for managing agent credentials, encrypted vault accounts, cryptographic unlock methods, and platform credential synchronization.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines terminal syntax, subcommands, and output formatting. For encryption schemes, vault key scaling, and secret masking rules, see the domain specifications:

- [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md)
- [Credential-Automation.md](../Credential-Automation.md)
- [Credential-Minting-and-Sync.md](../Credential-Minting-and-Sync.md)
- [Browser-Session-Migration.md](../Browser-Session-Migration.md)
- [Email-Login-Link-Forwarding.md](../Email-Login-Link-Forwarding.md)
- [Hard-Credential-Enrollment-and-Transfer.md](../Hard-Credential-Enrollment-and-Transfer.md)
- [Outbound-Secret-Shielding.md](../Outbound-Secret-Shielding.md)

```text
ah credentials [--json] [--compact] <SUBCOMMAND>

DESCRIPTION
  Manage credential accounts (registry, acquisition, encryption). Honors layered config;
  stores under `credentials.storage-path` (or resolved platform config dir/AH_HOME).

GLOBAL OPTIONS
  --json                        Emit machine-readable JSON for any subcommand output.
  --compact                     Use dense human output (affects list/encrypt-status).
```

### Secret prompts

Serves: CRED-AREQ11
([Credential-Automation.md § Secret prompts](../Credential-Automation.md#secret-prompts)).

Every `ah` prompt that reads a passphrase, password, key, token or other secret (the vault
passphrase of the [VAULT UNLOCK ORDER](#ah-credentials-unlock--lock), the passphrases of
[`passphrase change`](#ah-credentials-passphrase-change), `--passphrase` of an encrypted account,
`add --service`'s secret, `add amp`'s and `add muse`'s API keys, `2fa add-totp`'s seed, a secret that
`login --password-stdin` or `enroll --totp-key-stdin` reads when stdin is a terminal, and any
other) behaves the same way:

- **stdin is a terminal:** the prompt is written to stderr, echo is off while the answer is typed,
  and the terminal's previous echo setting is restored when the read ends, whether by Enter,
  end-of-input, an error or Ctrl-C. The answer is never written to stdout or stderr; a newline is
  written to stderr after it so the next output starts on its own line.
- **stdin is not a terminal:** one line is read from stdin and its line terminator (`\n` or
  `\r\n`) removed, with nothing else trimmed; nothing is turned off. Piped and scripted input
  keeps working.

A secret that is a document rather than a line, the provider credential JSON that
`mint --provider codex|gemini --from-stdin` reads, is read the same way up to end-of-input instead
of to the end of a line: on a terminal without echo, ended by Ctrl-D at the start of a line
(Ctrl-Z then Enter on Windows), the prompt naming that key; from a pipe, the whole input, with
nothing removed.

An empty answer is an error of the command that asked ("no vault passphrase provided" for the
vault passphrase). Prompts that do not read a secret (a yes/no confirmation) keep their echo.

### ah credentials mint

```text
ah credentials mint [OPTIONS]

DESCRIPTION
  Mint a provider soft credential through the provider's own login or an already-minted
  token file/stdin, store it in the local credential registry, and — when a local vault
  is initialized — seal it as an `ah-registry-credential/v1` object for `push`/`sync`. A
  rotating credential (a `codex login` ChatGPT login) is never sealed for every device (Q59):
  it stays on this device, and stderr says so; on the LLM proxy's own credential store it is
  taken into custody, as `add` and `import` take it there.
  `claude` runs `claude setup-token` (`LongLivedIssuedToken`); `codex` runs `codex login`
  and `gemini` runs the Gemini CLI OAuth flow, each in an isolated temporary HOME.
  The only encrypted copy is the vault object; a mint never writes the legacy `.enc` envelope. With no
  vault on the device the registry launch file (`keys/<account>/<agent>.json`, mode 0600) holds the
  credential and stderr says nothing was sealed. Re-minting into a legacy encrypted-at-rest account is
  refused (`ah credentials decrypt <account>` first). See
  [Credential-Minting-and-Sync.md](../Credential-Minting-and-Sync.md#minting-flow-claude-setup-token).

OPTIONS
  --provider <PROVIDER>         Provider to mint for: `claude`, `codex`, or `gemini` (default: claude).
  --account <NAME>              Account name/label to store the credential under (default: default).
  --vault-passphrase <P>        Vault passphrase (the VAULT UNLOCK ORDER of `unlock`; the prompt, without
                                echo, only on a terminal).
  --claude-bin <PATH>           Path to the Claude Code binary (default: claude).
  --from-stdin, --token-stdin   Read an already-minted credential from stdin instead of running login
                                (claude: the token, one line; codex, gemini: the credential JSON, to
                                end-of-input). On a terminal it is read without echo (Secret prompts).
  --from-file <PATH>            Read an already-minted credential from a file or agent home directory.
  --encrypted                   Refused for `mint`: the encrypted copy of a minted credential is the `ah-vault`
                                object (committing XChaCha20-Poly1305, UMK + 2SKD), never the legacy
                                passphrase-only `.enc` file. The flag stays so the error can name the remedy.
  --browser-cmd <CMD>           Browser command for the provider login (passed as $BROWSER).
  --device-code                 codex only: sign in with Codex's device-code flow (a verification URL
                                and a one-time code to confirm on any device with a browser); refused
                                for another provider or a server without it (`device_code_unavailable`).
                                AH_CODEX_AUTH_ISSUER (env) replaces the issuer with a loopback
                                server in a debug (test) build only; a release build refuses it
                                (the issuer receives the sign-in, so a redirect would phish it).
  --same-account                Into an existing account whose identity, or the new login's, is not
                                read from claims: assert, without a terminal, that they are one account.

  An `--account` the vault already lists as an active account gets a new credential of this
  device (decision Q85): the new login's identity must be the account's
  (`account_identity_mismatch`), its refresh token must not be one the account records
  (`refresh_token_shared`), and `--from-file` / `--from-stdin` (a login Agent Harbor did not
  see signed in) need the confirmation on a terminal that it was signed in on this device
  (`import_into_existing_account` without one). An account whose credential this device holds
  is re-minted in place, with the same checks.

CDP-ATTACHED CONSENT MINT (claude; M20 CM3)
  --browser-profile <NAME>      Attach to this managed Agent Browser Profile (e.g. one created by
                                `import --from-browser`) over CDP and click through the provider's
                                CLI-token consent page for the signed-in account. No paste. The
                                token is probed, stored as `LongLivedIssuedToken`, and sealed.
  --profile-dir <DIR>           Same, for a Chromium-family user-data directory (refused while a
                                browser has it open). Conflicts with --browser-profile.
  --consent-url <URL>           The consent page to drive (env: AH_MINT_CONSENT_URL). Required: no
                                real provider's page is built in until it is live-verified.
  --probe-url <URL>             Base URL of the 1-token inference probe (env: AH_MINT_PROBE_BASE_URL;
                                default: https://api.anthropic.com). https, or http on loopback only.
  --browser-bin <PATH>          Chromium-family executable (default: first of chrome, chromium, brave on PATH).
  --headless                    Run the attached browser headless. Default is a visible window so a
                                provider step-up can be completed by the user.
  --page-timeout <SECS>        Seconds the consent page may take to reach a recognised state, and the
                                token to appear after approval (default: 30).

  AH_MINT_BROWSER_ARGS (env) adds shell-quoted flags to the attached browser (for example
  `--no-sandbox` in a container); it is a diagnostic and test knob, not needed normally.

  The CDP flags conflict with --from-stdin and --from-file and apply to `--provider claude`.
  If the profile is not signed in, the consent page is not in the expected state, the token is
  malformed, or the probe fails, nothing is stored; the error says why and ends with the manual
  fallback (`ah credentials mint --provider claude --token-stdin`). See
  [Credential-Minting-and-Sync.md § CDP-Attached Consent Mint](../Credential-Minting-and-Sync.md#cdp-attached-consent-mint-cm3).

FULL-LOGIN CONSENT MINT (claude; Cloud Sessions CLD-M1)
  ah credentials mint --provider claude --full-login --browser-profile <NAME> [--account <NAME>]
                      [--expect-account-fingerprint <HEX>] [--browser-bin <PATH>] [--headless]

  --full-login                  Mint Claude Code's full claude.ai login (`claudeAiOauth` with
                                `user:profile` and `user:sessions:claude_code`, which cloud sessions,
                                `--teleport` and the cloud-session API need) instead of a setup token.
                                Agent Harbor runs Claude Code's own OAuth authorization-code grant
                                with PKCE: a loopback listener on 127.0.0.1, the authorize page
                                approved over CDP in the signed-in --browser-profile / --profile-dir
                                (same launch, lock and trusted-click rules as above; --consent-url and
                                --probe-url are not used), the code exchanged over the back channel,
                                the profile read. The login is held on this vault device (a
                                `rotating-token` entry with a holder record, never synced) and
                                recorded in the vault; it is refused before a browser starts when
                                this host is not an enrolled vault device (`ah credentials init`),
                                or when <ACCOUNT> holds a setup token (`setup-token-account`: mint
                                under `<ACCOUNT>-cloud` and link it with
                                `cloud.accounts.<ACCOUNT>-cloud.limits-account = "claude:<ACCOUNT>"`),
                                is held by another device or is encrypted at rest.
                                Into an existing account held here it is a re-authentication: the
                                login is replaced under the credential-file lock, the refresh journal
                                removed and the recorded refresh failure cleared.
  --expect-account-fingerprint <HEX>
                                The Claude account the login must belong to: 12 to 64 hex characters
                                of the SHA-256 of its account uuid (the 12-character form is what
                                the mint reports). A profile signed in to another account stores
                                nothing (`wrong-account`). Minting into an existing account always
                                compares with the account it records; one that records none (a
                                login imported before this design) needs this flag.
  --consent-by person|click     Who clicks Authorize on the recognised consent page (env:
                                AH_CLAUDE_CONSENT_BY; default person). `person`: the mint tells
                                stderr which window to use and to check "Logged in as", then waits
                                for the click without clicking; claude.ai's Authorize requires an
                                hCaptcha attestation automation does not get, and Agent Harbor does
                                not work around it. Refused with --headless. `click`: the driver
                                clicks (a provider page without an attestation, such as the
                                simulated one of the tests). Also taken by `relogin` and
                                `materialize --relogin`.
  --consent-wait-minutes <N>    How long a person has to click Authorize (default 10); after that
                                the mint fails `consent-not-given`.
  --authorize-url <URL>         The authorize page (env: AH_CLAUDE_OAUTH_AUTHORIZE_URL; default
                                https://claude.com/cai/oauth/authorize, which redirects to
                                https://claude.ai/oauth/authorize).
  --claude-ai-origin <URL>      The second origin the consent page may be served from (env:
                                AH_CLAUDE_AI_ORIGIN; default https://claude.ai, or the overridden
                                authorize page's own origin).
  --token-url <URL>             The token endpoint (env: AH_CLAUDE_OAUTH_TOKEN_URL; default
                                https://platform.claude.com/v1/oauth/token). The held refresh uses
                                the same host, so an override must end with /v1/oauth/token.
  --profile-url <URL>           The profile endpoint (env: AH_CLAUDE_OAUTH_PROFILE_URL; default
                                https://api.anthropic.com/api/oauth/profile).
                                An override of any of the four must be on a loopback address
                                (http or https): the token host receives the held refresh token.
                                Redirects are never followed. They are test and diagnostic knobs.

  Failures store nothing and name a code in brackets: `not-signed-in` (the profile is signed
  out; the re-login answers it), `reauth-required` (claude.ai's sign-in page instead of the
  consent page, even with the profile signed in; the re-login answers it with a forced email
  sign-in), `consent-not-given`, `setup-token-account`, `not-held`, `unexpected-page`, `consent-refused`, `unexpected-redirect`
  (the loopback listener received anything but one `/callback` with this request's `state`),
  `no-callback`, `exchange-failed`, `malformed-answer`, `insufficient-scope` (the grant lacks
  `user:profile` or `user:sessions:claude_code`), `profile-failed`, `wrong-account`,
  `no-vault-device`. stdout reports the account (its 12-character fingerprint, never the uuid),
  the plan and the scopes; no token, code or uuid is ever printed. See
  [Credential-Minting-and-Sync.md § Full-Login Consent Mint and Custody](../Credential-Minting-and-Sync.md#full-login-consent-mint-and-custody-cld-m1).

FULL-LOGIN RE-LOGIN AND LAUNCH MATERIALIZATION (claude; Cloud Sessions CLD-M1)
  ah credentials relogin <ACCOUNT> [--browser-profile <NAME>] [--account-email <ADDR>]
                      [--channel auto|login-mailbox|imap-read] [--window-seconds <N>] [--attempts <N>]
                      [--step-up-timeout-seconds <N>] [--expect-account-fingerprint <HEX>]
                      [--browser-bin <PATH>] [--headless] [--page-timeout <SECS>]
                      [--reset-backoff] [--json]
  ah credentials materialize <ACCOUNT> --claude-config-dir <DIR> [--margin-minutes <N>]
                      [--relogin [relogin options]] [--json]

  relogin                       Replace the held Claude full login of <ACCOUNT> on its holder: run
                                the full-login consent mint in the account's managed browser
                                profile (--browser-profile, else the one the mint recorded); when
                                the profile is signed out of claude.ai, sign it in through the email
                                magic-link channel first (the email-login driver of `ah credentials
                                email-forwarding login`, with the same --account-email, --channel,
                                --window-seconds, --attempts and --step-up-timeout-seconds) and mint
                                once more. The minted login must belong to the Claude account the
                                stored login records (--expect-account-fingerprint only when it
                                records none). The result is stored as a re-authentication. No
                                TOTP seed or password is used; a human check pauses for the
                                operator in the window. One re-login of an account runs at a time;
                                after a failed one the next waits 15 minutes, doubling to 24 hours
                                (`relogin-backoff`), and at most 3 login mails are requested per
                                account in any 24 hours (`relogin-mail-cap`).
  --reset-backoff               (relogin only) Clear the wait after failed re-logins first; the
                                mail cap still applies.
  materialize                   Write the held login for one launch into the account's own Claude
                                Code configuration directory: `<DIR>/.credentials.json` (0600,
                                directory 0700) with the current access token and the placeholder
                                refresh token `ah-vault-managed`, refreshing first under the held
                                lock when the access token expires within --margin-minutes
                                (default 30, at least 10). The default `~/.claude` (and HOME
                                itself) is refused, and so is a directory whose .credentials.json
                                holds a real refresh token (`foreign-login`; nothing is
                                overwritten).
                                stdout names the variables the launcher removes from the child
                                environment; no token is printed.
  --relogin                     When the held login is dead (`needs_login` or reuse detected),
                                run `relogin` first, then materialize. Without it the command fails
                                with the refresh failure's code and opens no browser.

  Failures name a code in brackets: the full-login mint's codes above, `refresh` (the held
  refresh failed; `ah credentials relogin` repairs a dead login), `not-held`, `sign-in-<code>`
  (the email driver's code: `sign-in-no-login-mail`, `sign-in-human-check-timeout`, ...) and
  `still-signed-out` (the email driver found the profile signed in but the authorize page still
  shows it signed out; nothing is retried or stored), `relogin-backoff`, `relogin-mail-cap`,
  `foreign-login` and `trusted-device-required` (the host is refused as an untrusted device: not
  an expired login, and no re-login is attempted).
  See [Credential-Minting-and-Sync.md § Full-Login Consent Mint and Custody](../Credential-Minting-and-Sync.md#full-login-consent-mint-and-custody-cld-m1).
```

### ah credentials login

```text
ah credentials [--json] login --provider <PROVIDER> --email <ADDRESS> --vendor-base <URL> [OPTIONS]

DESCRIPTION
  Log in to a provider in a real Chromium that `ah` starts, and seal what the login yields as
  vault objects. Runs the M2 provider login adapter (Codex, Grok, Gemini, Copilot, Cursor) over a
  CDP-driven tab: it types into the sign-in pages as a person would, follows the redirects, and
  reads the pages and cookies the adapter's contract names. The browser is launched with the login
  posture (AutomationControlled off, no --enable-automation, a user agent and client hints of a
  regular browser, login hosts outside any proxy). Only your own accounts, on this workstation, with
  you present. Behaviour: [Credential-Automation.md § Product Path](../Credential-Automation.md#product-path-ah-credentials-login-m2).

  The page contracts are those of the hermetic vendor fixtures: a real vendor whose pages differ
  stops the run fail-closed at the first page it does not recognise. Nothing is stored unless the
  whole login succeeded.

OPTIONS
  --provider <P>                codex | grok | gemini | copilot | cursor.
  --account <NAME>              Account name the objects are stored under (default: default). Refused
                                when it is already a registry account for the same agent.
  --email <ADDRESS>             The account's sign-in identifier. For gemini, the Google account the
                                browser must be signed in as (any other is refused, not captured).
  --password-file <FILE>        Account password: first line of FILE.
  --password-stdin              Account password: first line of standard input.
                                (Otherwise the environment variable AH_LOGIN_PASSWORD. There is no
                                password flag. gemini takes none: it never types a Google credential.)
  --vendor-base <URL>           The provider origin the page contract applies to (https; http only on
                                loopback). Required.
  --login-host <HOST>           More hosts kept out of any proxy (repeatable; the vendor base's host
                                always is).
  --vault-passphrase <P>        Passphrase that seals the objects (env: AH_VAULT_PASSPHRASE). Required.
  --executor <ID>               Executor id for executor-scoped objects (default: local).
  --browser-profile <NAME>      Run in this managed Agent Browser Profile (locked for the run).
  --profile-dir <DIR>           Run in this Chromium user-data directory (refused while a browser has
                                it open). Conflicts with --browser-profile. Neither: a throw-away
                                profile; gemini requires one of the two.
  --browser-bin <PATH>          Chromium-family executable (default: first of chrome, chromium, brave).
  --headless                    No window. Accepted only against a loopback vendor.
  --page-timeout <SECS>         Time a page may take to load after navigating or submitting (20).
  --operator-wait <SECS>        gemini: how long to wait for you to confirm the sign-in before stopping
                                with exit 3 (600).
  --client-id <ID>              OAuth client id the CLI is registered as (codex defaults to Codex's;
                                grok and gemini require it).
  --redirect-uri <URI>          The CLI's loopback redirect URI, http with an explicit port. Default:
                                http://localhost:1455/auth/callback (codex); a free loopback port
                                (grok, gemini).
  --cursor-flow <api-key|native>  cursor: dashboard API key (shared; default) or the CLI native login
                                (access + refresh tokens, per executor).
  --token-name <NAME>           copilot / cursor: name of the token or key to create (agent-harbor).
  --token-days <N>              copilot: requested lifetime in days (90; the organization may shorten it).
  --json                        Emit the result as JSON (also accepted before the subcommand).

  AH_MINT_BROWSER_ARGS (env) adds shell-quoted flags to the browser (for example --no-sandbox in a
  container); a diagnostic and test knob.

  The browser process inherits none of Agent Harbor's own secrets (Credential-Threat-Model.md § 3,
  control 15).

STORED OBJECTS (vault objects; kinds follow the credential taxonomy)
  codex    rotating-token, executor-scoped (auth.json shape)
  grok     rotating-token, executor-scoped (auth.json entry keyed <issuer>::<client-id>)
  gemini   long-lived-issued-token, shared (oauth_creds.json shape) and browser-session,
           executor-scoped (the vendor's cookies only; a device-bound cookie is recorded)
  copilot  long-lived-issued-token, shared; the token holds only the Copilot Requests permission.
           Vault-object only: `login copilot` writes no registry account, so `list` and `agent
           start --account` cannot select it and the command says so; `add copilot` stores one.
  cursor   api-key flow: long-lived-issued-token, shared; native flow: rotating-token, executor-scoped

SECOND FACTORS AND THE OPERATOR
  A second-factor page goes to the challenge hook: a TOTP factor enrolled in the vault for --account
  is solved unattended; with none the run fails closed (exit 4). `gemini` types nothing: when the
  profile is not signed in it shows the sign-in page in the visible window, prints a prompt on
  stderr and waits for you to sign in yourself and press Enter; with no terminal input it stops
  (exit 3).

OUTPUT
  stdout: one line per sealed object, or with --json the ah-credentials-login/v1 document (provider,
  account, executor, the stored objects' agent/kind/scope/path/expiry, registryAccount=false,
  challengesAnswered, operatorEscalations, typedFields = the field NAMES typed, browser). Prompts and
  progress go to stderr. No token, cookie, password, passphrase, code or URL is ever printed.

EXIT CODES
  0  success
  1  failure: invalid arguments, a page outside the contract, a vendor rejection or automation
     refusal, a storage error
  2  usage error
  3  operator action required (Google sign-in not completed; nobody at the terminal)
  4  a second factor was required and none could be used
  On every non-zero exit nothing was stored.
```

### ah credentials scan

```text
ah credentials scan --browsers [--json] [--browser-home <DIR>]

DESCRIPTION
  Survey the personal browser profiles on this machine (read-only) and report, per profile,
  its directory, display name and signed-in email, and which AI-provider and web-mail
  sessions it holds. Reads Chromium `Local State` / `Preferences` / cookie metadata and
  Firefox `profiles.ini` / `prefs.js` / cookie metadata. Never reads cookie values, never
  unlocks the OS keystore, never opens saved-password stores (`Login Data`, `logins.json`,
  `key4.db`), never writes into a browser directory. Detection rules, browser locations
  and the never-list: Credential-Minting-and-Sync.md § Browser Scan.

OPTIONS
  --browsers                 Scan installed personal browsers (required: the only scan source today).
  --json                     Emit the `ah-browser-scan/v1` JSON document instead of the table
                             (also accepted before the subcommand: `ah credentials --json scan`).
  --browser-home <DIR>       Resolve browser locations under <DIR> instead of the user's home
                             (env: AH_PERSONAL_BROWSER_HOME; the flag wins). <DIR> must exist.

EXIT STATUS
  0 when the scan ran (finding nothing is not an error; unreadable or malformed browser files
  are reported as issues). Non-zero when `--browsers` is missing or <DIR> does not exist.
```

Human output prints one row per detected `(browser, profile, service)` and one `(none)` row per
profile without sessions, then the issues:

```text
BROWSER         PROFILE               NAME        EMAIL                SERVICE   CATEGORY     STATE    MIGRATABILITY
Google Chrome   Default *             Personal    alice@example.test   claude    ai-provider  active   migratable
Google Chrome   Default *             Personal    alice@example.test   gmail     webmail      active   device-bound
Google Chrome   Profile 1             Work        bob@example.test     chatgpt   ai-provider  expired  migratable
Firefox         abcd1234.default *    default-release  -               (none)
issues:
  Google Chrome / Profile 2: Preferences is not valid JSON (expected value at line 1 column 1)
```

`*` marks the default profile; `-` marks an unknown field. The JSON document has the shape below;
`email` is the primary signed-in email and `accountEmails` lists every distinct one, `expiresAt` is
the latest explicit expiry among the matching cookies (`null` when only browser-session cookies
match), and `issues` hold human-readable notes (never secret material):

```json
{
  "schema": "ah-browser-scan/v1",
  "browserHome": "/path/given/with/--browser-home or null",
  "browsers": [
    {
      "id": "chrome",
      "name": "Google Chrome",
      "family": "chromium",
      "dataDir": "/home/alice/.config/google-chrome",
      "issues": [],
      "profiles": [
        {
          "dir": "Default",
          "path": "/home/alice/.config/google-chrome/Default",
          "displayName": "Personal",
          "email": "alice@example.test",
          "accountEmails": ["alice@example.test"],
          "isDefault": true,
          "issues": [],
          "sessions": [
            {
              "service": "claude",
              "category": "ai-provider",
              "state": "active",
              "confidence": "session-cookie",
              "cookieNames": ["sessionKey"],
              "hosts": [".claude.ai"],
              "expiresAt": "2027-01-01T00:00:00Z",
              "migratability": "migratable"
            }
          ]
        }
      ]
    }
  ]
}
```

### ah credentials import --from-browser

```text
ah credentials import --from-browser [<BROWSER:PROFILE>]
  [--all-profiles]
  [--provider <claude|chatgpt|cursor|gemini|grok>]
  [--refresh]
  [--browser-home <DIR>]
  [--mint-tokens [--consent-url <URL>] [--probe-url <URL>] [--browser-bin <PATH>] [--headless]]
  [--vault-passphrase <P>]
  [--dry-run] [--json]

DESCRIPTION
  Bulk-import authenticated personal browser profiles into the vault (M20, Collector B). The
  read-only scan's discovered `(browser, profile, provider)` rows are the selection input:
  each selected pair maps 1:1 to a distinct Agent Harbor account (`<provider>-<slug>`) and a
  dedicated managed Agent Browser Profile of the same name — several profiles are never
  merged into a single `default` profile. Provider cookies are decrypted to cleartext on this
  machine (the Safe Storage key is resolved once per run and reused across all profiles read), written into the managed profile's Chromium store, and the profile is sealed
  into the vault. The sealed object is the managed profile's
  `acct/<account>/browser-profile` vault object. Setting `AH_CHROME_SAFE_STORAGE_PASSWORD` to a non-empty value makes
  that password the only Safe Storage key source: the macOS keychain is not consulted and there
  is no fallback to it, so a wrong password yields sessions that cannot be decrypted (skipped
  with a reason). Unset it to use the keychain. The managed profile's `metadata.json` records the login expectation and a
  `sourceBrowserProfile` provenance block so a later `--refresh` re-reads the same source.

  Only `active`, `migratable` AI-provider sessions are imported; an expired session, a
  device-bound (DBSC / Google / Microsoft) session, or a web-mail session is skipped with the
  reason shown. Capture today is cookies-only (no `localStorage`) and decrypts Chromium `v10`
  values, so a Linux libsecret (`v11`) or Windows App-Bound (`v20`) store yields no importable
  cookies and is skipped; Safari source stores are not read. `localStorage`/full-state capture,
  email-forwarding setup (`--setup-email-forwarding`) is a later M20 chunk (Planned, below).

OPTIONS
  <BROWSER:PROFILE>          Import one profile, e.g. `Chrome:Default` (browser id or display
                             name, case-insensitive; profile directory, case-insensitive).
  --all-profiles             Import every discovered profile's importable provider sessions.
  --provider <P>             Restrict to one provider.
  --refresh                  Re-read the recorded `sourceBrowserProfile` of every browser-
                             imported managed profile and refresh its sealed session (no new
                             accounts are created). Honors `--provider`.
  --browser-home <DIR>       Resolve browser locations under <DIR> (env: AH_PERSONAL_BROWSER_HOME).
  --vault-passphrase <P>     Unlock the vault for sealing (flag → AH_VAULT_PASSPHRASE → prompt).
                             When the vault stays locked the sessions are written locally and
                             `ah credentials push` seals them later.
  --dry-run                  Report what would be imported without writing anything.
  --mint-tokens              After the import, mint a CLI token per newly imported claude pair: attach
                             to that pair's own managed profile over CDP, drive the consent page
                             (`--consent-url`, required), probe the token, store it as the account
                             `<account>-token`, and seal it. Strictly one profile at a time. A
                             `chatgpt`/`codex` pair is skipped with a reason. Two pairs of one provider
                             reporting the same organization: the later token is discarded
                             (`duplicate-org`). Not combinable with `--refresh`. The mint flags are
                             those of `mint` above.
  --json                     Emit the `ah-browser-import/v1` document (one result per pair:
                             `browser`, `profile`, `provider`, `account`, `status`
                             (`imported`/`refreshed`/`would-import`/`skipped`/`failed`),
                             `detail`, `vaultObject`, plus the source profile's human name `profileName` and signed-in `email`
                             from the browser's `Local State` (null when unknown), and a top-level
                             `keystoreUnlocks`: how many times the run resolved the Safe Storage key
                             (a Keychain lookup on macOS unless the password override is set),
                             0 or 1 however many profiles were read). With `--mint-tokens` each result also carries
                             `mint` (additive; consumers of `v1` that ignore unknown fields are
                             unaffected, and the `schema` tag stays `ah-browser-import/v1`):
                             `status` (`minted`/`duplicate-org`/`skipped`/`failed`/`would-mint`),
                             `account` (the token account, when minted), `orgFingerprint` (12 hex
                             characters of SHA-256 of the organization id, never the id),
                             `duplicateOf` (the account that already holds that organization),
                             `detail`. The table gains a TOKEN column.

EXIT STATUS
  0 when every selected pair imported, refreshed or was skipped with a reason. Non-zero when
  no source is selected, a `Browser:Profile` selector is invalid, or a selected pair could not
  be written or sealed (status `failed`), or a requested mint ended `failed` (the session import
  itself stays done). `duplicate-org` and `skipped` mints are not failures.
```

### ah credentials add / import

```text
ah credentials add <codex|claude|cursor|gemini|grok|agy|amp|goose|qwen|copilot|muse> [NAME] [--encrypted] [--passphrase <P>]
ah credentials import <codex|claude|cursor|gemini|grok|agy|opencode|amp|goose|qwen|copilot|muse> [NAME] [--encrypted] [--passphrase <P>]
ah credentials import muse [NAME] [--secret-file <auth.json>]

DESCRIPTION
  `add` launches agent-specific acquisition in an isolated temp HOME, extracts credentials,
  writes a registry entry, and marks status active/expired based on extraction metadata.
  On a device with a vault it then seals a shareable entry for `push`/`sync`. A login whose
  payload carries a refresh token anywhere, from a provider whose refresh tokens rotate (Codex,
  Claude, `grok login`), is recorded with `credential_kind` `rotating-token`, as `import`
  records it, and is **never sealed for every device** (Q59): it is stored on this device
  only, `--json` reports `vault_object: null`, and `add` prints a note saying so plus the
  concurrent-use warning. `push --include-rotating` hands it over to the LLM proxy host; on the
  proxy's own store `add` takes custody of it instead. `ah credentials mint` follows the same
  rule for a rotating credential (`--provider codex`). Other payloads (an API key such as `XAI_API_KEY`, or a Google
  login from `agy` or `gemini`, whose refresh token does not rotate) keep an unrecorded kind
  and print no warning.

  `import` copies the login the agent already holds on this host (home directory, OS
  keyring) into a registry entry without re-authenticating. `antigravity` is an alias of
  `agy`; `agy` is read from the OS keyring first, then from its two token files (see
  [3rd-Party-Agents/AntiGravity.md](../3rd-Party-Agents/AntiGravity.md#ah-credentials-import-agy)),
  and when nothing usable is found the error names every location checked.

  An imported login whose payload carries a refresh token anywhere, from a provider whose
  refresh tokens rotate (a `grok login`, Codex or Claude OAuth login), is recorded with
  `credential_kind` `rotating-token`, is not sealed into the vault, and prints the
  concurrent-use warning plus a note that only `ah credentials push --include-rotating`
  moves it, by handing it over to the LLM proxy host (it is never sealed for every device,
  Q50). Other imported payloads are sealed on a device with a vault, as `add` does.
  That includes an `agy` or `gemini` Google login: Google refresh tokens are not replaced on
  refresh and stay valid until revoked or unused for six months
  ([Google: Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)),
  so the login is shareable and a plain `push` uploads it. Which providers rotate is one table
  ([Credential-Automation.md](../Credential-Automation.md#credential-kinds-and-multi-executor-sync-strategy)). With `--json`, the output of both `add` and
  `import` includes `credential_kind` and `vault_object` (null when not sealed); the notes
  go to stderr.

  On the remote LLM proxy's credential store (a store whose `llm-proxy-store.json`, written
  by `llm-api-proxy serve-remote`, names this host's vault device), `add` and `import` of a
  Codex ChatGPT login, a `grok login` OIDC login, an Amp OAuth login or Claude Code's
  claude.ai login (`claudeAiOauth`; decision Q40) take the login into custody instead of
  sealing it: they retire the other local copies (a native file such as `~/.codex/auth.json`
  only after a per-file confirmation on the terminal; without a terminal nothing is stored
  and the command exits non-zero listing the files), write a holder record into the account
  entry, replace the account's vault object with a secret-free tombstone, and refresh the
  login once so a dead login fails here. `--encrypted` is refused for `codex` and `grok` on
  such a store before anything is acquired (the proxy cannot open an encrypted entry). With
  `--json`, the output adds `"held": true`. Never retire a Codex copy with `codex logout`:
  it revokes the login at the provider
  ([Remote-LLM-Proxy-Held-Login-Custody.md § How a login reaches the proxy host](../Remote-LLM-Proxy-Held-Login-Custody.md#how-a-login-reaches-the-proxy-host)).
  For Claude Code the copy retired is the `claudeAiOauth` entry of its `.credentials.json`
  (`$CLAUDE_SECURESTORAGE_CONFIG_DIR`, `$CLAUDE_CONFIG_DIR`, `~/.claude`, `~/.config/claude`),
  whose other logins (`mcpOAuth`) stay; on a macOS proxy host custody of it is refused, because
  Claude Code keeps the login in the login Keychain, which Agent Harbor never modifies. A Claude
  API key or setup token is stored as before.

  On every store (not only that one), `add` and `import` of an `agy` `consumer` login or a
  `gemini` "Sign in with Google" login (served without custody: Google refresh tokens do not
  rotate) record the agent's Google OAuth client in the account (`google_oauth_client`), read
  from the agent installed on this host (`AH_AGY_BINARY` / `AH_GEMINI_BINARY`, else `agy` /
  `gemini` on `PATH`), so the proxy can refresh the login; the client travels with the login
  when it is pushed, and the secret is never part of Agent Harbor itself. When none is found a
  note says so and the login is stored anyway; on the proxy's store `pull` records a missing
  client from the agent installed there. Until then the proxy reports
  `remote_proxy_google_login_needs_login` (`oauth_client_unavailable`), with a message saying
  that no client is recorded and no refresh was attempted
  ([Remote-LLM-Proxy-Google-Logins.md](../Remote-LLM-Proxy-Google-Logins.md), decisions Q32,
  Q48 and Q51).

  `import opencode` reads OpenCode's logins as OpenCode does: `OPENCODE_AUTH_CONTENT` when it
  holds JSON, else `$XDG_DATA_HOME/opencode/auth.json` (default
  `~/.local/share/opencode/auth.json`). It stores **one account per login it can serve**,
  named `<NAME>-<kind>` (`zen`, `go`, `copilot`, `chatgpt`, `supergrok`, or the provider id of
  a provider key), or `<NAME>` alone when there is exactly one; `NAME` defaults to
  `opencode-<timestamp>`. Every name is checked before anything is stored:
  - an OpenCode Zen or Go key, the GitHub Copilot login (a static `gho_` token; a GitHub
    Enterprise login is skipped) and an OpenAI, Anthropic or Google API key become `opencode`
    accounts, stored as OpenCode stores the entry and sealed like any static key;
  - the ChatGPT login becomes a `codex` account and the SuperGrok login a `grok` account
    (OpenCode signs in with the Codex and grok CLIs' OAuth clients; decision Q39). Both rotate,
    so they are imported only on the remote LLM proxy's credential store, which takes them into
    custody as a Codex or grok import does. OpenCode's own `auth.json` is a native copy, and it
    also holds OpenCode's other logins, so custody retires only the entries it takes (`openai`,
    `xai`), after the per-file confirmation: the original file is kept, renamed
    `auth.json.retired-by-agent-harbor-<timestamp>` (mode `0600`, never deleted), and
    `auth.json` is atomically rewritten without those entries, keeping every other login and
    mode `0600`. Without a terminal nothing is stored or changed and the command exits
    non-zero. A held login of either family serves `codex` (or `grok`) and `opencode` sessions
    alike. Elsewhere they are skipped with a note: a second copy beside OpenCode's would be
    revoked by the provider's reuse detection.
  - A name that is taken by an account of another agent serving the same sessions is refused
    before anything is stored: an OpenCode session names its account by name only, so an
    `opencode` account and a held `codex` or `grok` login of one name would shadow each other
    (decision Q39); `import codex` and `import grok` on the proxy store refuse the name of an
    `opencode` account the same way. The rotating logins are taken into custody before any
    static account is written, so a failed custody leaves no account of the import behind.

  Every other entry (other providers' keys, other OAuth logins, well-known enterprise logins,
  a remote proxy placeholder) is skipped with its reason on stderr; with no servable entry the
  command fails. With `--json`, `import opencode` prints one document: `action`, `agent`,
  `source`, `accounts` (each with `account`, `agent`, `opencode_provider`, `credential_file`,
  `held`, `vault_object`) and `skipped` (`provider`, `reason`). `add opencode` is refused:
  sign in with `opencode auth login` (or `/connect` in OpenCode), then import. The OpenCode
  Console login (`opencode console login`) is not imported: it serves organisation
  configuration, not inference, and stays on the device.

  `add cursor` with `CURSOR_API_KEY` set stores that Cursor user API key (`{"CURSOR_API_KEY":
  …, "token_kind": "issued-token"}`, static and shareable, sealed like any static key) and runs
  no login; the remote LLM proxy's placeholder is refused. Without it, `add cursor` acquires
  the Cursor login as before. On the remote LLM proxy host a Cursor key is exchanged for its
  access token by the proxy itself, and a Cursor login (`import cursor`) is served without
  custody until its access token expires
  ([Remote-LLM-Proxy-Cursor.md](../Remote-LLM-Proxy-Cursor.md), decisions Q45-Q46).

  `add amp` stores an Amp API key (`sgamp_user_…`, `sgamp_sa_…`): from `AMP_API_KEY`, else
  typed on a terminal without echo; another shape and the remote proxy's placeholder are
  refused. An API key is static and shareable, the recommended fleet credential: it is sealed
  for sync like any static key, and the remote LLM proxy presents it on `ampcode.com`. No Amp
  login flow runs.

  `import amp` reads the login Amp holds for its server (`AMP_URL`, else
  `https://ampcode.com/`) from `$XDG_DATA_HOME/amp/secrets.json` (default
  `~/.local/share/amp/secrets.json`): `apiKey@<server>` and `oauth-refresh-token@<server>`.
  An API key is stored as `add amp` stores it. An OAuth login (`amp login`, WorkOS) rotates
  its refresh token, so, like OpenCode's ChatGPT login, it is imported only on the remote LLM
  proxy's credential store, and only for `https://ampcode.com/`: an OAuth login of another
  server is refused everywhere before anything is fetched or retired, naming why (the proxy
  serves `ampcode.com` alone, so custody would retire Amp's working copy for a login no session
  could use). That store takes it into custody with the WorkOS client id and API URL
  the server's `GET <server>/api/auth/oauth-config` names (fetched trusting
  `NODE_EXTRA_CA_CERTS`, else `SSL_CERT_FILE`, as Amp does; over TLS only). The API URL
  receives the refresh token at every refresh, so it must be an `https` origin on the server's
  own host or one of its subdomains (production: `authapi.ampcode.com`); an answer naming any
  other host is refused, changing nothing. The remote LLM proxy presents only accounts of
  `https://ampcode.com/` (another server's key is stored but never served). Custody retires
  only that server's two entries of `secrets.json` (the original kept as
  `secrets.json.retired-by-agent-harbor-<timestamp>`, the file rewritten atomically with its
  other servers' entries) after the per-file confirmation. Elsewhere it is refused, changing
  nothing, with a pointer to `add amp`. Amp's ChatGPT, SuperGrok, Claude and Cursor
  subscriptions are linked to the Amp account on Amp's servers, so they need no import
  ([3rd-Party-Agents/Amp.md § Credentials](../3rd-Party-Agents/Amp.md#credentials)).

  `add muse` stores a Meta API key for Muse Code, read as one line from stdin or typed on a
  terminal without echo; an empty answer, a key with inner whitespace and the remote proxy's
  placeholder are refused. It is stored as Muse's `{"api_key": …}` entry, a static key sealed
  for every device. `import muse` reads Muse's file-backend `auth.json`
  (`$XDG_CONFIG_HOME/muse/auth.json`, else `~/.config/muse/auth.json`, or the file
  `--secret-file` names; `--secret-file` is refused with any other agent) and stores its
  `providers.meta` entry verbatim: an API key, or a Meta-account login, which is recorded
  `rotating-token` and stays on this device (single holder, never handed over: the proxy does
  not serve Muse) until the measurement of CRED-AREQ14 shows sharing it is safe. A
  `schema_version` other than 1 or an entry of another shape is refused, and the source file is
  never written. Muse's Keychain and Secret Service items are not read; with no file login the
  import is refused with the command that signs Muse in once more into a temporary file and
  imports it ([Credentials-Management.md § `ah credentials import`](../Credentials-Management.md#ah-credentials-import-agent-name)).
  `ah muse` projects either credential into its launch home's `.config/muse/auth.json` (mode
  `0600`) ([Credential-Automation.md § Muse Code](../Credential-Automation.md#muse-code-an-api-key-and-a-meta-account-login)).

  `add goose` stores one key of one of Goose's API-key providers, read from the environment:
  `GOOSE_PROVIDER` names the provider (`openai`, `anthropic`, `google`, `xai`, `openrouter`),
  else exactly one of `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GOOGLE_API_KEY`, `XAI_API_KEY`,
  `OPENROUTER_API_KEY` must be set; `GOOSE_MODEL` is recorded when set. The payload is
  `{"GOOSE_PROVIDER", "<PROVIDER>_API_KEY", "GOOSE_MODEL"?}`. `import goose` reads Goose's own
  configuration: the provider and model of `config.yaml` (`$GOOSE_PATH_ROOT/config`, else
  `$XDG_CONFIG_HOME/goose`) or the environment, and the key from the environment, then
  `secrets.yaml`, then Goose's OS keyring entry (service `goose`, user `secrets`; not read when
  `GOOSE_DISABLE_KEYRING` or `AH_DISABLE_KEYCHAIN_FALLBACK` is set). Goose's `chatgpt_codex` and
  `xai_oauth` logins (its `tokens.json`) rotate: like OpenCode's ChatGPT and SuperGrok logins
  they are imported only on the remote LLM proxy's credential store, as a held `codex` or `grok`
  login that serves Goose sessions too, and custody retires Goose's `tokens.json` after the
  per-file confirmation; elsewhere they are refused, changing nothing (decision Q57). Another
  provider (`gemini_oauth`, `github_copilot`, Databricks, Vertex AI, a self-hosted endpoint) is
  refused, naming it. A Goose account named like a held `codex` or `grok` login is refused: both
  would serve Goose sessions.

  `add qwen` stores `OPENAI_API_KEY` with its endpoint `OPENAI_BASE_URL` (default
  `https://dashscope.aliyuncs.com/compatible-mode/v1`) and, when set, `OPENAI_MODEL`. The
  endpoint must be one the remote LLM proxy serves: DashScope's `dashscope`, `dashscope-intl`
  and `dashscope-us` hosts at `/compatible-mode/v1`, the Coding Plan's
  `coding[-intl].dashscope.aliyuncs.com/v1`, or `https://api.openai.com/v1`. `import qwen` reads
  `security.auth.apiKey` / `.baseUrl` and `model.name` of `$QWEN_HOME/settings.json` (default
  `~/.qwen`). A Qwen OAuth login (`oauth_creds.json`) is refused: Qwen discontinued it on
  2026-04-15.

  `add copilot` stores the GitHub token of `COPILOT_GITHUB_TOKEN`, `GH_TOKEN` or `GITHUB_TOKEN`
  (`{"COPILOT_GITHUB_TOKEN", "token_kind": "issued-token"}`); `import copilot` reads the
  `github.com` login of Copilot CLI's plaintext `$COPILOT_HOME/config.json` (default
  `~/.copilot`). Only `gho_` and fine-grained `github_pat_` tokens are stored: a classic `ghp_`
  token (which Copilot refuses), an expiring `ghu_` token and the remote proxy's placeholder
  are refused, and a login in the OS keychain is stored with `add`. Goose, Qwen Code and
  Copilot accounts are static and sealed for sync like any static key; the remote LLM proxy
  presents each on its provider's or endpoint's host only
  ([Remote-LLM-Proxy-Goose-Qwen-Copilot.md](../Remote-LLM-Proxy-Goose-Qwen-Copilot.md),
  decisions Q53-Q55).

  **NAME is an account the vault already lists** (decision Q85): `add` runs the agent's own
  sign-in and `import` reads the agent's login, and either records it as a new credential of
  that account held by this device (`minted_by` `sign-in` or `import`), never a second
  account. Its identity, read from its claims, must be the account's
  (`account_identity_mismatch` otherwise; an unknown identity on either side needs the
  operator's assertion: a terminal prompt, or `add --same-account`), and its refresh token must
  not be one the account records (`refresh_token_shared`). `import` into an account that
  already has a credential asks on a terminal whether the login was signed in on this device
  and is refused without one (`import_into_existing_account`, naming `add`); it then retires
  the agent's own copy (a native file after its per-file confirmation). A login of the
  identity of another active account under a new NAME is refused
  (`account_exists_under_other_name`, naming it). A shareable credential (an API key, a
  setup token, a Google login) is not minted into an existing account in this release.

OPTIONS
  --encrypted                   Store the new account encrypted at rest.
  --passphrase <P>              Passphrase to use when `--encrypted` is set (prompts if omitted).
  --same-account                `add` into an existing account: assert the identity without a terminal.

EXAMPLES
  ah credentials add codex "work-codex"
  XAI_API_KEY=xai-... ah credentials add grok "metered-xai"
  ah credentials add cursor --encrypted --passphrase "s3cr3t"
  CURSOR_API_KEY=key_... ah credentials add cursor fleet-cursor
  ah credentials import claude work-claude
  ah credentials import grok work-grok
  ah credentials import opencode work
  AMP_API_KEY=sgamp_user_... ah credentials add amp fleet-amp
  ah credentials import amp work-amp
```

### ah credentials add / import --service

```text
ah credentials add    --service <SERVICE> --credential <NAME> --kind <bearer_token|oauth_subscription|api_key>
                      [--secret <S>] [--egress-host <HOST>]... [--vault-passphrase <P>]
                      [--oauth-flow <pkce|device-code>] [--client-id <ID>] [--client-secret <S>] [--scope <SCOPE>]...
                      [--redirect-port <PORT>]
ah credentials import --service <SERVICE> --credential <NAME> --kind <KIND> [--secret-file <FILE>] [same options]

DESCRIPTION
  Seal a **named service credential** (a secret beyond the agent logins) into the vault, keyed by
  `(--credential, --service)`, under its own per-secret DEK (no new crypto). Re-adding rotates in
  place. The secret comes from `--secret`, `--secret-file` (import), `AH_SERVICE_SECRET`, or a prompt.

  `--egress-host` (repeatable) records the exact hosts the credential may be released to: each an
  exact lowercase DNS name (no scheme, path, port, userinfo or wildcard, `xn--` for internationalized
  names). The out-of-process credential broker releases the secret only to the hosts in both this
  list and the connector manifest's `allowed_egress_hosts`
  ([Department-SaaS-Connectors](../Department-SaaS-Connectors.md#credential-vault-acquisition-and-egress-brokering)).

  **OAuth connectors.** For `--service` one of `quickbooks`, `xero`, `hubspot`, `salesforce`,
  `google-workspace`, `google-analytics`, `docusign` with `--kind oauth_subscription` and no secret
  supplied, the command signs in at the provider and seals a token **bundle**: the access token as the
  credential's secret, and, beside it, the refresh token, expiry, OAuth client, token endpoint and
  egress hosts. The refresh token is only ever used by the broker, which refreshes the access token
  itself and re-seals the rotated set; the agent sandbox is given the placeholder
  `ah_broker_ref:<service>:<name>`, never a token. `<service>` is the `service` the connector
  Extension declares for the credential (operator decision H), so a connector's credential must be
  sealed under exactly that `--service` and `--credential`. A bundle obtained elsewhere is imported as JSON
  (`--secret` or `--secret-file`); a bare token for one of these services is refused.

  There is no built-in OAuth client: register an application with the provider and pass its
  `--client-id`. `--oauth-flow pkce` (the default when a browser is available) opens the browser and
  listens on a loopback redirect (Authorization Code + PKCE, RFC 7636 / RFC 8252); `device-code`
  prints a code to enter at the provider (RFC 8628; Google and Salesforce only). Scopes default to
  read-only; `--scope` replaces them. Salesforce and DocuSign serve the API from a per-tenant host, so
  `--egress-host` is required for them.

  **The prompt never blocks headlessly.** With a terminal attached the sign-in runs inline (also
  inside tmux) and its prompts go to stderr, never stdout. With **no terminal and `$TMUX` set**
  (an agent started the command in the operator's tmux session) the command does not start and does
  not wait: it exits non-zero with `operator_prompt_required_tmux` and the `tmux split-window`
  command to run in a new split of your own window, so the sign-in and the vault passphrase prompt
  happen in your pane. With no terminal and no tmux it exits with `operator_prompt_required`.

OPTIONS
  --service <NAME>              The service the credential is for (e.g. `figma`, `stripe`, `quickbooks`)
  --credential <NAME>           The credential's name (e.g. `figma-pat`). For an OAuth connector:
                                1-64 letters, digits, `_` or `-` (it appears in the placeholder)
  --kind <KIND>                 `bearer_token`, `oauth_subscription` or `api_key`
  --secret <S>                  The secret, inline (also `AH_SERVICE_SECRET`; prompts if omitted)
  --secret-file <FILE>          `import`: read the secret (or an OAuth bundle as JSON) from a file
  --vault-passphrase <P>        Vault passphrase (flag, then `AH_VAULT_PASSPHRASE`, then a prompt)
  --egress-host <HOST>          An exact host the credential may be sent to (repeatable)
  --oauth-flow <FLOW>           OAuth connectors: `pkce` or `device-code`
  --client-id <ID>              OAuth connectors: the OAuth client id of your registered application
  --client-secret <S>           OAuth connectors: the client secret of a confidential application
                                (prefer the `AH_OAUTH_CLIENT_SECRET` environment variable)
  --scope <SCOPE>               OAuth connectors: a scope to request, replacing the read-only defaults (repeatable)
  --redirect-port <PORT>        OAuth connectors, PKCE: a fixed loopback port for the redirect URI
                                (`http://127.0.0.1:<PORT>/callback`), for providers that require the
                                redirect URI to be registered exactly (default: any free port)
  --json                        Output JSON (never contains a token)

EXAMPLES
  ah credentials add --service stripe --credential stripe-restricted-key --kind api_key --egress-host api.stripe.com
  ah credentials add --service quickbooks --credential qbo-write-oauth --kind oauth_subscription --client-id <ID>
  ah credentials add --service salesforce --credential sf-oauth --kind oauth_subscription --client-id <ID> \
      --egress-host acme.my.salesforce.com --oauth-flow device-code
```

### ah credentials list

```text
ah credentials list [OPTIONS]

DESCRIPTION
  Display accounts grouped by agent with status indicators; secret values are masked
  and never printed to stdout. JSON output includes `name`, `agent`, `aliases`,
  `encrypted`, `status`, `created`, `last_used`.

  Every account the vault lists is shown, with one indented line per credential: label,
  kind, holder (`held here`, `held by <device>`; `, served by the LLM proxy`, or `, not
  served` for a credential the custodian holds without serving it), state, whether its
  secret is here, and `conflict: <code>` when the operator must act
  (`account_identity_mismatch`, or `concurrent_creation` for a credential recorded under a
  creation of the name made on another device before it saw the vault's entry: listed under
  the account, never dropped). JSON adds per account `state`, `identity` (`claims`,
  `asserted` or `unknown`; never the hash), `plan`, `limits`, `in_vault`,
  `identity_shared_with` and `credentials[]` (`id`, `label`, `kind`, `credential_kind`,
  `state`, `minted_at`, `minted_by`, `holder`, `holder_state`, `secret_here`,
  `active_here`, `local_copy`, `in_vault`, `conflict`, `pool_member`)
  ([Vault-Account-Credentials-Operations.md § CLI presentation](../Vault-Account-Credentials-Operations.md#cli-presentation-q90)).
  A login this device stores that the vault has not recorded is listed as a credential
  `not yet in the vault`.

OPTIONS
  --scope <SCOPE>               Filter by scope (system, user, repo, session)
  --compact                     Use compact single-line format
  --json                        Output credentials list as JSON
```

### ah account-limits

`ah account-limits` is the same view as `ah credentials status` under a verb of its own
(`specs/Account-Limits-Dashboard.md` § CLI; milestone AL34). "What are my
limits" is its own question, and `ah credentials status` answers it as a second
job beside a credential's health.

```text
ah account-limits [ACCOUNT] [OPTIONS]

DESCRIPTION
  Every account's usage-limit windows, reset times and availability. Takes
  exactly the options `ah credentials status` takes, with the same defaults,
  and renders through the same code, so the table, the single-account view and
  the --json shape are identical. Never prints a secret.

  Reads the local daemon's account-limits REST API, with the same
  daemon-start, GUI-token and offline-fallback behaviour as
  `ah credentials status` (below). Milestone AL33 makes the fleet hub the
  source this pulls from, so that the view is every reporting device's
  readings rather than this machine's; the verb itself does not change.

OPTIONS
  The options of `ah credentials status`: [ACCOUNT], --provider, --agent,
  --sort, --json, --watch, --refresh, --timeout-seconds, and --history with
  --since, --scope and --limit.
```

Whether `ah credentials status` keeps its limits table once this verb exists is
open (AL34's manual step); until it is settled both are served, from one
implementation.

⚠ Since AL42 (operator decision of 2026-10-30; implemented) the verb reads the
fleet view from the hub, with a marked local fallback, takes the hub options,
and prints the WebUI dashboard's dense table in the WebUI's default order; the
block above is AL34's. Its full command surface is
[account-limits.md](account-limits.md).

### ah credentials status

> ⚠ **Implemented (AL42, operator decision of 2026-10-30).** The fleet view has its
> own read verb, [`ah account-limits`](account-limits.md), with the WebUI
> dashboard's columns and order. This command stays the credential-centric view
> (badges, `--refresh`, `--history`), and both read the **hub** first: from
> AL42 a plain read goes to the hub with the catalog entry's credential, the
> daemon's `?view=local` routes (when it runs; never started for a read) or its
> database read-only become the marked local fallback (stderr line, exit status
> 3), and the command takes `--hub <NAME>`, `--local`, `--no-fallback` and
> `--hub-timeout <DURATION>` with the meanings of
> [account-limits.md § Hub selection and the local copy](account-limits.md#hub-selection-and-the-local-copy).
> `--refresh` still asks the local daemon and reads the hub once the refreshed
> rows reached it (Account-Limits-Dashboard.md § CLI, "Transport from AL42").
> With no hub configured the daemon path below is unchanged, marked `local_only`
> ("This device's data only (no hub configured)"). The exit statuses are those of
> [account-limits.md § Exit status](account-limits.md#exit-status). The AL16 sync
> line on stderr becomes the view line ("Fleet view from hub hub-a", or the
> fallback line).

```text
ah credentials status [ACCOUNT] [OPTIONS]

DESCRIPTION
  Show usage-limit windows, reset times, availability and credential expiry
  for every account (or one account), from the daemon's account-limits store.
  Never prints a secret. Reads the local daemon's account limits REST API,
  starting the daemon when it is not running, with a connection-bound GUI
  token minted over its control socket (the daemon revokes it when the
  command exits, however it exits). When no daemon can be reached, opens the
  daemon database read-only, prints the stored state and says "daemon not
  running; showing stored observations" on stderr (exit status 0). A
  database that has no account limits store yet is an error; it is never
  migrated by this command.

ARGUMENTS
  [ACCOUNT]                     One account: <agent>:<name>, a registry name or an
                                alias (a name several agents share selects each).
                                No match is an error. Without --json, ACCOUNT
                                prints the single-account view (below) rather
                                than the table.

OPTIONS
  --provider <P>                Filter by limit provider (anthropic, openai-chatgpt, ...)
  --agent <A>                   Filter by agent (claude, codex, ...)
  --sort <availability|provider>
                                Order of the accounts (default: provider).
                                provider: grouped by limit provider; within
                                one, weekly-depleted accounts by their weekly
                                reset, soonest first (none stated last), then
                                5h-depleted ones by their 5-hour reset, then
                                the rest by weekly remaining share, most
                                first (no weekly reading last); ties by
                                account id (AL45, operator request 2026-11-02;
                                Account-Limits-Dashboard.md § "Pacing and the
                                underutilization score")
  --hub <NAME>                  The hub, a [servers.<name>] catalog name
                                (default: credentials.account-limits.sync-server);
                                a URL is refused (exit status 2). AL42
  --local                       Read this device's local copy instead of the hub
                                (exit status 0). AL42
  --no-fallback                 Never read the local copy: when the hub cannot be
                                read, print nothing and exit 4. AL42
  --hub-timeout <DURATION>      How long to wait for the hub before the fallback
                                (default: credentials.account-limits.hub-timeout,
                                3s; 1s to 60s). AL42
  --json                        Machine-readable output: the REST list shape
                                ({now_ms, accounts}). With --watch, one JSON
                                object per line (NDJSON): {"event": <name>,
                                "data": <payload>}, starting with "snapshot",
                                then "window_updated" and "credentials_updated"
  --watch                       Keep the view live over the daemon's SSE stream
                                until Ctrl-C (exit status 0). The table (or the
                                single-account view) is redrawn on every event
                                and re-read every 30 s; offline, the database is
                                re-read every 2 s

  --refresh                     Ask the daemon for a manual refresh of every
                                listed account (after ACCOUNT, --provider and
                                --agent narrow the list) and wait for it, then
                                print the refreshed view (milestone AL11). It
                                works with credentials.account-limits.refresh-enabled
                                off: that key governs unattended refresh only.
                                One line per account on stderr says how its
                                refresh went: "refreshed from the provider API
                                (N windows)", or why it was not refreshed: "no
                                refresh source yet" (no collector supports the
                                account: API keys), "backing off until HH:MM", "the
                                access token has expired; it is renewed the next
                                time the agent runs", "the stored credential is
                                encrypted ...". An account that cannot be
                                refreshed is not an error. With no daemon
                                reachable, the stored state is printed and the
                                command exits non-zero ("no refresh was made").
                                A Claude setup-token account, which has no
                                quota-free usage API, is refreshed by one
                                bounded probe of the Messages API (max_tokens 1)
                                whose limit headers are recorded (milestone
                                AL25): "refreshed by a one-token probe of the
                                Messages API (N windows)". It is allowed even
                                with credentials.account-limits.probe.enabled
                                off (an explicit refresh is the operator's), but
                                at most once per account per probe.min-interval
                                ("not refreshed: probed recently; next probe
                                allowed at HH:MM") and never for an account in
                                probe.exclude-accounts ("not refreshed: probes
                                are turned off for this account ...").
  --timeout-seconds <N>         The longest wait for --refresh (default 120,
                                1-3600). Accounts still running then are
                                reported as such and the stored state is shown.

  --history <WINDOW>            Print the stored history of one window of the one
                                account ACCOUNT names, instead of the view
                                (milestone AL18; requires ACCOUNT, conflicts
                                with --watch and --refresh). WINDOW is a window
                                kind: 5h (or rolling_5h), weekly, daily,
                                monthly, per_minute, credits, overage, other. A
                                name several agents share is refused (name it
                                as <agent>:<name>). Reads
                                GET /api/v1/account-limits/{account_id}/history,
                                or the database read-only when no daemon can be
                                reached (with the offline note). With --json,
                                prints the route's answer ({now_ms, account_id,
                                window_kind, scope, limit, truncated, rows}).
  --since <DURATION|RFC3339>    With --history: only rows observed since then,
                                a duration back from now (90m, 36h, 7d, 2w) or
                                an RFC 3339 time. All stored rows when omitted
                                (history keeps 48 h in full, then one row per
                                hour to 30 days and one per day to 180 days).
  --scope <SCOPE>               With --history: the window's scope (opus,
                                sonnet, ...); the account-wide window when
                                omitted.
  --limit <N>                   With --history: at most N rows, the newest
                                (1-5000, default 1000). When older rows were
                                left out, a footer says so ("truncated" in
                                --json).

OUTPUT
  The table (no ACCOUNT argument) has one row per account. Invented example:

    ACCOUNT                        PLAN  5H          WEEKLY     OTHER            AVAILABLE    CREDENTIAL               SESSION · 2FA      AGE
    claude:work-a                  max   72% ↺1h12m  41% ↺3d4h  -                now          setup token · 355d left  9d · TOTP+passkey  3m proxy
    claude:fresh-b                 -     —           —          —                no data yet  setup token · 364d left  none · TOTP        —
    claude:ci-key (anthropic-api)  -     —           —          —                no data yet  API key · no expiry      -                  —
    codex:team-1                   -     12% ↺4h40m  97% ↺18h   -                now          OAuth access · 6h left   -                  28m api
    grok:web                       -     —           —          —                no data yet  session · 9d left        9d · none          —
    amp:main                       -     -           -          no limit source  unknown      -                        -                  -
    — no data yet: run a prompt with the account to populate it, or `ah credentials status --refresh`

  ACCOUNT is <agent>:<name>. There is no PROVIDER column: the agent prefix
  implies the limit provider (claude: anthropic, codex: openai-chatgpt,
  gemini and agy: google-code-assist, ...). When an account's limit provider
  is not the one its agent implies, it follows in parentheses
  ("claude:ci-key (anthropic-api)"). --json keeps limit_provider and
  --provider filters on it.

  PLAN is the plan tier. The column is printed only when at least one listed
  account has one; a row without one then prints "-". Where the tier comes
  from is in Account-Limits-Dashboard.md § CLI.

  5H and WEEKLY are the account-wide windows as "72% ↺1h12m" (used share,
  time until reset); a window whose reset passed since it was last observed
  prints its reset time only, "reset at 14:05" (the friendly local clock:
  "Thu 15:00", "Oct 31, 09:30"), with no share (milestone AL51), and still
  counts as 0 % for AVAILABLE and the order; the single-account view prints
  "reset 14:05 — not observed since". `--json` serves the window unchanged
  (`used_percent` 0, `status` `unknown`). ☐ Planned (AL54): on a terminal with
  `NO_COLOR` unset or empty, each share in 5H, WEEKLY and OTHER is coloured by
  severity (green below 75 %, amber from 75 %, red from 90 % and when limited);
  off a terminal or under `NO_COLOR` the bytes are unchanged. The table draws no
  bar. ☐ Planned (AL55): dead accounts (retired, or a login expired or signed
  out for 7 days) are left out of the table with a one-line counting footer,
  `--dead` and `--all` list them, and `--json` still carries every account
  (Account-Limits-Dashboard.md § Dead accounts). OTHER is any
  other window ("opus 88% ↺3d4h", "2 windows ≤35%") or a credits balance
  ("credits 50.00", "credits 12.50 usd", "credits unlimited"; a balance,
  never a percentage). A window the account does not have prints "-".

  An account whose provider reported bankable rate-limit resets (milestone
  AL27) ends OTHER with a note in the provider's words: "resets: 3 banked"
  (Codex), "resets: 1 available" or "resets: next: 18:00" (Claude), with
  "(stale)" for a stale reading and "(passed; not observed since)" once a
  stated next availability has gone by. 0 is shown ("resets: 0 banked"); an
  account without the feature has no note. The single-account view lists
  the reading as "banked resets" with its source and age, and "unconfirmed"
  for a Claude account (its mapping is not yet confirmed on the wire).
  --json carries the served reset_credits object. Reading it sends nothing:
  the count rides the usage answer the agent or the collector already gets,
  and no reset is ever claimed.

  No data yet is not unknown. An account whose limit provider has a readable
  source but that has no observation yet prints "—" under 5H, WEEKLY, OTHER
  and AGE and "no data yet" under AVAILABLE, and the table ends with the
  footer shown above. An account whose provider exposes no limits (a Gemini
  API key, an agent with no known provider) prints "no limit source" under
  OTHER and "unknown" under AVAILABLE; that is not an error and adds no
  footer. Both rest on one rule, LimitProvider::has_limit_source, served as
  no_limit_source.

  AVAILABLE is "now", "in 22m" (a held limit), "signed out", "invalid",
  "limited" (limited with no reset time), "no data yet" or "unknown". An
  overage window is never a limit: one the provider rejected reads "extra
  usage: not available" under OTHER and leaves AVAILABLE as it is.

  Account health (decision Q95, Remote-LLM-Proxy-Account-Selection.md
  § Account health): on a host that runs the remote LLM proxy, the proxy's
  health file in this store (account-health.json) is read too. An account
  the proxy marked unhealthy (provider 401s persisted past the window, or a
  second channel confirmed them) reads "unhealthy (401)" under AVAILABLE,
  whatever its windows say: no session is given it. A suspect one (a 401
  whose episode has neither persisted nor lapsed) keeps its value with
  "· 401 suspect" appended ("now · 401 suspect"). A lapsed or recovered
  episode changes nothing in the table.

  CREDENTIAL is the coding agent's credential on the newest device: its kind,
  then the expiry that decides whether it still works, rounded down to one
  unit ("355d", "6h", "45m", "<1m"):
    setup token · 355d left       a Claude setup token (long-lived issued token)
    issued token · 80d left       another agent's long-lived issued token
    OAuth access · 6h left        an OAuth login with a valid access token
    OAuth refresh · 30d left      access token expired; the refresh token's
                                  stated expiry (the agent renews with it)
    OAuth · refresh not stated    access token expired; no refresh expiry stated
    session · 9d left             a browser-session credential ("session" alone
                                  when no expiry is stated)
    API key · no expiry           a static API key (an expiry if one is recorded)
    setup token · expired         the deciding expiry has passed
    issued token · >1y left       more than 365 days ahead (see below)
    OAuth access · expiry implausible
                                  an access token "expiring" more than 365 days
                                  ahead (see below)
  The signed-in state never replaces the badge: "signed out" or "invalid"
  is shown under AVAILABLE and on the single-account view's "Signed in"
  line, so a refused credential still says what it is and when it expires.
  OAuth covers both refresh-token kinds (rotating, and Google's reusable
  logins). No expiry more than 365 days ahead is counted down: a Claude
  setup token, the longest-lived credential named here, lasts a year and a
  browser cookie at most 400 days (RFC 6265bis § 5.6.1). Beyond that a
  badge says ">1y"; an access token lives hours to days, so one "expiring"
  beyond it is a placeholder or a timestamp in the wrong unit and reads
  "expiry implausible", never a countdown such as "26733d left". The
  single-account view prints the stored time either way. A held login prints its custody state instead ("held, access ok
  52m"; [Remote-LLM-Proxy-Held-Logins.md § Failure behaviour of held logins](../Remote-LLM-Proxy-Held-Logins.md#failure-behaviour-of-held-logins)).

  SESSION · 2FA is the soft browser session and the hard credentials
  (Credential-Automation.md § The Soft and Hard Credential Model), the two
  halves named once by the header: the session's time left ("9d", ">1y",
  "expired", "no expiry" when held with no stated expiry, "none"), a middle
  dot, and the enrolled second factors ("TOTP+passkey", "email", "none"):
  "9d · TOTP+passkey", "none · TOTP", "9d · none". An account with neither
  prints "-", and the column is printed only when at least one listed
  account has a session or a factor.

  AGE is the newest observation's age and source ("3m proxy"), with
  "(stale)" when it is older than its freshness budget. A stale reading is
  not only marked: the daemon refreshes it in the background through the
  account's active path (milestone AL25; Account-Limits-Dashboard.md
  § "Staleness-triggered refresh and the setup-token probe"), and the command
  never waits for that. While a refresh of the account is in flight, AGE
  ends with " · refreshing…" ("3h proxy (stale) · refreshing…", "— ·
  refreshing…" before the first reading), and the single-account view adds
  "Refreshing  since 12s (stale, anthropic.oauth_usage)". An account with an
  OAuth login is refreshed for free through its usage API; a setup-token
  account only by the bounded probe, so prefer an OAuth login for accounts
  checked often.

  Width: with PLAN hidden, no inline provider and no stale reading, a table
  like the one above, with one extra window under OTHER, fits 120 columns. On a terminal the table is fitted to
  its width; off a terminal it is unstyled and never truncated.

  The single-account view (an ACCOUNT argument, without --json) prints one
  block per selected account. Invented example:

    claude:work-a
      Limit provider     anthropic
      Plan               max (from the stored credential or registry telemetry)
      Signed in          signed in
      Available          now
      Agent credential   setup token · 355d left
        kind             setup token (long-lived-issued-token)
        device           dev-laptop
        access token     -
        refresh token    -
        issued token     in 355d15h (2028-01-05 23:00 UTC)
        last verified    2h ago (success)
        refresh urgency  none
      Soft credential    browser session, expires in 9d2h (2027-01-24 10:00 UTC), device dev-laptop
      Hard credentials   TOTP+passkey enrolled
        passkey          "desk-key", enrolled 2026-09-01
        TOTP             "phone", enrolled 2026-09-01
      Windows
        5h               72% ↺1h12m  (proxy, 3m ago)
        weekly           41% ↺3d4h  (proxy, 3m ago)

  An account with a health record of the proxy (decision Q95) has a
  "Health" block after "Available". Invented example:

      Available          unhealthy (401)
      Health             unhealthy since 2026-10-27 12:04 UTC
        why              3 × 401 (authentication_error) over 3m10s, persisting past the 3m window
        401s             3 from 2026-10-27 12:01 UTC to 2026-10-27 12:04 UTC (window 3m, at least 2)
        second channel   unavailable via none at 2026-10-27 12:01 UTC: no account-page check is available on this proxy host

  An account its organization refuses (RLP-AREQ7) reads "refused by its
  organization since <time>" in AVAILABLE (the table's cell and this view),
  and its block adds the re-checks, the operator's note follows, and an
  episode that ended within 30 days keeps its block with how it ended.
  Invented example, refused, then resolved:

      Available          refused by its organization since 2026-11-07 15:40 UTC
      Health             unhealthy since 2026-11-07 15:40 UTC
        why              refused by its organization (oauth_org_not_allowed): its subscription access is disabled; someone outside the fleet has to restore it, and the proxy re-checks until it does (or run `ah credentials verify` once it is)
        refusals         2 from 2026-11-07 15:40 UTC to 2026-11-07 15:41 UTC
        re-checks        3, last 2026-11-08 09:40 UTC refused (permission_error), next 2026-11-08 10:40 UTC
        second channel   not checked yet
      Note               unpaid invoice; owner pays by Nov 10 (noted 2026-11-08 08:12 UTC)

      Health             healthy since 2026-11-08 10:41 UTC
        why              recovered by a successful re-check after 2 × failure (last oauth_org_not_allowed)
        refusals         2 from 2026-11-07 15:40 UTC to 2026-11-07 15:41 UTC
        re-checks        4, last 2026-11-08 10:41 UTC restored (200)
        resolution       refusal resolved 2026-11-08 10:41 UTC by recheck after 19h
        second channel   not checked yet

  "since" is when it was marked (unhealthy; for the organization's refusal,
  when it first refused the account), when its first 401 came
  (suspect) or when it recovered (healthy). "next" is the proxy's own
  schedule (`next_recheck_at_ms`). "resolution" reads "by recheck" or "by
  verification". "why" names the rule that
  decided: the 401s persisting past the window, "confirmed by the second
  channel (account_page)", "marked unhealthy if 401s persist for 3m (at
  least 2 of them)" while suspect, "recovered by a successful response" or
  "by a successful verification", or "did not recur within 3m" for a
  lapsed episode. The class in parentheses is the provider's error code,
  never its message. "second channel" is the check's outcome (confirmed,
  denied, unavailable), its method, its time and its detail, or "not
  checked yet".

  On a host that runs the remote LLM proxy, an account the proxy's admission
  gate decided on (MAS-AREQ9, Credentials-Management.md § Weekly-window
  admission, Observation) has the gate's latest decision on it, from the
  proxy's file in this store (account-admissions.json): the window that
  gated it, the outcome (admitted, refused with its reason, or unavailable
  with why), when, the live sessions the gate counted, and the headroom it
  used against the projected consumption, in the gated window's units
  (points of 100 for a percent-only window). The weekly gate's headroom is
  the remaining weekly quota less the reserve; the 5-hour gate's is
  (1 - margin) times the binding window's effective remainder. Every number
  is the gate's own: the proxy copies the decision the gate returned, and
  the command evaluates nothing again. Invented examples, weekly and 5-hour:

      Gating window      weekly
      Admission          refused (over_budget) 5m ago by the weekly gate, 3 live sessions
        headroom         28.0 (remaining 33.0 less reserve 5.0)
        projected        29.0 up to the weekly reset in 1d (load 1.036)

      Gating window      5-hour
      Admission          admitted 2m ago by the 5-hour gate, 2 live sessions
        headroom         51000.0
        projected        41000.0 (load 0.804)

  A refusal's reason is over_budget (the projected consumption exceeds the
  headroom), no_budget (the headroom is not positive: the weekly reserve
  takes all that is left, or the 5-hour window has nothing left) or closed
  (the 5-hour gate only: the consumption fits the headroom but not the
  lowered threshold of an account it closed). An unavailable gate names
  why (no_reading, stale_reading, no_capacity, no_estimate, invalid_config,
  unusable_input) and has no headroom line: the shipped cap applies.

  The agent credential's expiries are the newest device's ("refresh token
  not stated" for OAuth with no stated refresh expiry); the soft session is
  the newest device's that holds one; the hard credentials are every factor
  enrolled on any device, by kind and label, never a seed or code. The plan
  names the source that reported it, or "not reported yet". An account with
  no data yet prints "Windows  no data yet" and the footer; one with no
  limit source says so. "Devices N (newest: ...)" follows when more than one
  device reported facts. Times in this view are UTC.

  --json is the REST list shape; every existing field is unchanged. Each
  account also carries the optional credential_summary
  ({agent_credential {kind, label, device_id}, soft {present,
  expires_at_ms, device_id}, hard {factor_kinds, factor_count},
  plan_tier_source}), which is what the two badges render
  (Account-Limits-Dashboard.md § REST API). An account with a health record
  of the proxy (decision Q95) also carries health: the record as the proxy
  stored it ({account_id, state, first_failure_at_ms, last_failure_at_ms,
  failures, failure_class, window_ms, min_failures, unhealthy_at_ms?,
  cause? (persisted | second_channel_confirmed | organization_refused),
  second_channel? {outcome,
  at_ms, method, detail?}, recovered? {cause (success | verified | recheck),
  at_ms}, refused_since_ms?, next_recheck_at_ms?, rechecks?,
  last_recheck_at_ms?, last_recheck_outcome? (refused | restored |
  inconclusive), last_recheck_detail?}) with state as of now and why, the
  human view's explanation. An account the operator noted (ah credentials
  note; RLP-AREQ7) also carries note and note_at_ms, on the account itself, with
  or without a health record. An account the proxy's admission gate decided
  on (MAS-AREQ9) also carries admission: the record as the proxy stored it
  ({at_ms, window (five_hour | weekly), five_hour_limit (present | absent |
  unknown), outcome (admitted | denied | unavailable), reason?,
  live_sessions, load?, threshold, budget?, projected?, weekly? {capacity,
  remaining, reserve, time_left_ms, projected}}); budget is the headroom the
  gate used, and load is left out when it is not finite. All three are
  added by the command from this host's store (the proxy's health and
  admissions files and the registry), not served by the daemon; --watch
  --json does not carry them yet.

  --history prints one line per stored reading of the window, oldest first.
  Invented example:

    claude:work-a · weekly · 3 rows
    OBSERVED          USED  STATUS   RESET             SOURCE  DEVICE
    2026-10-19 09:12  22%   ok       2026-10-23 08:00  proxy   dev-laptop
    2026-10-22 17:40  64%   ok       2026-10-23 08:00  api     dev-laptop
    2026-10-25 11:05  100%  limited  2026-10-30 08:00  proxy   dev-desk

  Times are local. USED is the share, or the count or balance in its unit
  ("12/50 messages", "12.5 usd") when the provider reports no share. A row
  is the reading as observed: no presumed reset is applied. A reading that
  lay in the storing database's future reads "(future)" after its status.
  An empty range prints "no stored history of weekly for claude:work-a in
  this range".

EXAMPLES
  ah credentials status
  ah credentials status claude:work-a
  ah credentials status claude:work-a --json
  ah credentials status --agent codex --sort availability --watch
  ah credentials status --refresh --provider anthropic
  ah credentials status claude:work-a --history weekly --since 7d
  ah credentials status claude:work-a --history 5h --since 2026-10-24T00:00:00Z --json
```

### ah credentials note

```text
ah credentials note <ACCOUNT> <TEXT>
ah credentials note <ACCOUNT> --clear

Store a short free-text note on an account of this host's registry, with
the time it was written: typically why the provider refuses the account and
who resolves it ("unpaid invoice; owner pays by Nov 10"). One note per
account; a new one replaces the old. At most 500 characters, on one line
(surrounding whitespace is dropped, control characters are refused), and
not empty (--clear removes it; clearing no note is not an error); it must
not hold a secret (it is shown on every surface that shows the account). A
refused note changes nothing. ACCOUNT is <agent>:<name>, a name or an alias
of this host's registry; a name several agents share asks for the agent, and
a credential selector is refused. ah credentials status shows it in the
account's single-account view (a "Note" line after the health block), --json
as note and note_at_ms. Never a metric label. Design:
Remote-LLM-Proxy-Account-Selection.md § Tracking a refusal to its
resolution (RLP-AREQ7).

EXAMPLES
  ah credentials note claude:work-b "unpaid invoice, subscription paused; owner to pay"
  ah credentials note claude:work-b --clear
```

### ah credentials refresh-usage

```text
ah credentials refresh-usage [ACCOUNT] [--once] [--json] [--timeout-seconds <N>]

DESCRIPTION
  A compatibility alias of `ah credentials status --refresh [ACCOUNT]`
  (Account-Limits-Dashboard.md § CLI; milestone AL11): one manual refresh
  through the daemon's refresh scheduler, then the refreshed view. It runs
  with credentials.account-limits.refresh-enabled (and its alias
  credentials.usage-refresh.enabled) off; those keys govern unattended
  refresh only. It returns after the one pass: the foreground loop it used
  to run is gone. Like `status --refresh` it covers every account type: a
  Claude setup-token account is read by the bounded probe (milestone AL25).

OPTIONS
  --once                        Accepted and ignored (every run is one pass)
  --json                        As for `status --json`
  --timeout-seconds <N>         As for `status --timeout-seconds`
```

### ah credentials set

```text
ah credentials set <NAME> [OPTIONS]

DESCRIPTION
  Store or update a credential in the local encrypted vault. When run interactively,
  prompts securely on stderr to prevent secrets appearing in shell history.

OPTIONS
  --value <SECRET>              Secret value (recommended only for automated scripts)
  --scope <SCOPE>               Storage scope (user [default], repo, session)
  --expires-at <TIMESTAMP>      Optional expiration timestamp (RFC 3339)
```

### ah credentials remove / delete

```text
ah credentials remove <ACCOUNT> [--force] [--json]
ah credentials delete <ACCOUNT> [--force] [--json]

DESCRIPTION
  Remove an account or vault credential and delete both plaintext and encrypted files.
  Errors on unknown accounts. `delete` is an alias of `remove`.

  `remove` acts on this device's registry only. An account the hub's fleet view lists
  because a device that is gone still names it cannot be removed here. ☐ Pending (AL55-hub,
  blocked until the operator assigns its owner): `ah account-limits forget <ACCOUNT>` would
  hide it from the hub's listing, reversibly ([account-limits.md](account-limits.md)).

  When `ah credentials email-forwarding setup` recorded a login mailbox for the account, the
  mailbox is revoked on its recorded server first. If that revoke fails, the account is kept and
  the command exits non-zero naming the server; `--force` removes it anyway and prints the
  `email-forwarding revoke` command to run later. A server answer of `404` counts as already
  revoked.

  A **retired** account (the copy of a login another device now holds, see
  `ah credentials list`) is removed with its renamed `.retired-<timestamp>` key file and the
  AH-managed agent home copies that carry the same refresh token; this is how the operator
  confirms a retirement. A **held** account on the proxy host is removed with its key file
  and refresh journal; its tombstone stays in the vault (nothing is revoked at the provider,
  and no device revives a retired copy of it), and a later login under the same name
  replaces it.

  An account this device's vault has sealed is also recorded as removed: a **deletion
  tombstone** replaces its vault object, the next `push` (or background sync pass) uploads
  it, and a `pull` on another device removes that device's copy and does not bring the
  account back ([Deleting an account across
  devices](../Credential-Minting-and-Sync.md#deleting-an-account-across-devices)). The
  report says what happened to the vault side: `--json` `vault_removal` is `tombstoned`,
  `not-synced` (the account was never sealed, so there is nothing to propagate),
  `pending` (the vault could not be unlocked without a prompt; the removal is sealed by
  the next unlocked push) or `holder-kept` (the proxy host's custody record stands).

  **An account of the vault, or one credential of it** (decision Q89, `<agent>:<name>`,
  `<name>`, or `<agent>:<name>/<credential>` with the credential's label or id) is removed
  from any device: deletion tombstones over the account entry and every credential entry and
  status object of it, or over the one credential (the account stays); each holder deletes its
  secret at its next sync. Destroying a login another device holds asks on a terminal, naming
  each holder, and without one is refused unless `--force`. On a device keeping a retired copy
  of it, the copy is deleted first and nothing else is removed in that run; a retired copy is
  not removed while a handover of it from this device is under way (its journal exists, or the
  vault records the handover pending). Removing a credential flagged `concurrent_creation` or
  `account_identity_mismatch` is how such a flag is settled.

OPTIONS
  --service <NAME>              Remove the named service credential from the vault instead
  --force                       Remove the account even when its login mailbox cannot be revoked,
                                and a login another device holds without a terminal confirmation
  --json                        Output JSON confirmation
```

### ah credentials disable / enable

```text
ah credentials disable <ACCOUNT> [--reason <state>] [--detail <text>] [--json]
ah credentials enable  <ACCOUNT> [--force] [--from-vault] [--dry-run] [--json]
```

The same two verbs as `ah accounts disable` and `ah accounts enable`, with the same behaviour,
exit codes and `--json` (`standing`): record or clear an account's synced standing (`state`,
`detail`, `since`, `source`) and, with `enable --from-vault`, re-register an account whose sealed
objects are in the vault but in no registry. Specified in
[Account-Onboarding.md § `ah accounts disable` and `ah accounts enable`](../Account-Onboarding.md#ah-accounts-disable-and-ah-accounts-enable-milestones-ob9-to-ob11);
the requirement is `MAS-AREQ8` of [Credentials-Management.md](../Credentials-Management.md).
`ah credentials note` is unchanged: a host-local free-text note, no state. `retire` is not a
disable: it removes the secret from every device. As for the group's other verbs, `--json` is also
accepted before the subcommand (`ah credentials --json disable <ACCOUNT>`).
`enable --from-vault` takes the vault passphrase from `AH_VAULT_PASSPHRASE` or the prompt on a
terminal, never from a flag (unlike `pull`'s `--passphrase`), registers the account through the
registration `pull` runs, and `--dry-run` with it previews and changes nothing; `--force` with
`--from-vault`, and `--dry-run` without it, are usage errors.
`ah credentials list` shows a non-active account's standing in place of its status word, and
`ah credentials status` shows it in place of its availability (`no: payment_expired since Nov 14,
by operator: card expired`); both add `standing` to `--json`.

### ah credentials retire

```text
ah credentials retire <ACCOUNT>[/<CREDENTIAL>] [--force] [--json]

DESCRIPTION
  Retire an account of the vault, or one credential of it, from any device (decisions Q73,
  Q89). A retired account stays listed with no secret anywhere: every holder deletes its key
  file and refresh journal at its next sync, and the LLM proxy stops serving it. A retired
  credential leaves its account active; a reusable one's secret is dropped (the oldest other
  reusable credential becomes primary). The entries are sealed here and uploaded by the next
  push or background sync. Destroying a login another device holds asks on a terminal,
  naming each holder, and without one is refused unless `--force`. Nothing is revoked at the
  provider. A retired account comes back only through a new login under its name.

OPTIONS
  --force                       Retire a login another device holds without a terminal confirmation
  --json                        Output JSON
```

### ah credentials merge

```text
ah credentials merge <ACCOUNT> --into <ACCOUNT> [--same-account] [--json]

DESCRIPTION
  Merge two accounts the operator confirms are one provider account (decision Q82 rule 5;
  never done automatically: `list` and `status` name the accounts that share an identity).
  Each credential of the first is re-recorded under the second with its id, label (suffixed
  on a collision) and holder, the first name becomes an alias of the second, and the first
  entry becomes a deletion tombstone naming the second. Key files are not moved. Refused
  (`account_identity_mismatch`) when both identities are read from claims and differ; when
  either is not, the operator asserts it on a terminal or with `--same-account`. Every write
  is idempotent: an interrupted merge is completed by running it again.

OPTIONS
  --into <ACCOUNT>              The account the first is merged into
  --same-account                Assert, without a terminal, that the two are one account
  --json                        Output JSON
```

### ah credentials verify

```text
ah credentials verify <ACCOUNT> [--passphrase <P>] [--method <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--json]

DESCRIPTION
  Decrypts if needed and validates the stored credential payload. On success updates
  `last_used` and sets status to `active`. Limit windows the provider probe's response
  reports are recorded in the account limits store of the daemon database
  (`source = provider_api`); `--json` prints the account's usage window from that store
  (its weekly window, else its 5-hour window, else the API-key requests window) as `usage`.

  A Claude setup token (`CLAUDE_CODE_OAUTH_TOKEN`, scope `user:inference` only) is never
  sent: it can make no metadata call, and an inference call would spend quota. It is
  checked structurally and by its stated expiry: past it the status is `expired`, otherwise
  `active` with `api_verified` null (Account-Limits-Dashboard.md § `account_credential_facts`,
  "Verifying a Claude setup token"). The text output says so: "<account> checked: not probed
  (setup token); its structure and stated expiry are valid", never "verified successfully",
  because a revoked setup token passes this check and only a turn shows that it was refused.
  A success resets the registry status to `active` and clears the failure backoff, so it is
  also the remedy for an account an older build's verify left `error`.
```

### ah credentials reauth / refresh

```text
ah credentials reauth <ACCOUNT> [--passphrase <P>] [--method <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--allow-kind-change] [--claude-bin <PATH>] [--json]
ah credentials refresh <ACCOUNT> [--mode <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--passphrase <P>] [--vault-passphrase <P>] [--remote --executor <ID>] [--executor-url <URL>]

DESCRIPTION
  Re-run acquisition for an existing account, replacing stored credentials and refreshing
  `last_used`/status. `--method native` runs the agent's normal login flow; `--method web`
  routes browser-based subscription login through an Agent Harbor browser profile.
  For a login held by the remote LLM proxy on this host, the holder record is kept, its
  recorded refresh failure is cleared, the status is set back to `active`, and any refresh
  journal of the replaced login is removed under the credential-file lock.
  The credential kind is preserved: a Claude account holding a setup token
  (`long-lived-issued-token`) is re-minted as a setup token through the `ah credentials mint
  --provider claude` code path, keeping its name, id and shared tier. Turning it into a regular
  login (`rotating-token`) needs `--allow-kind-change` (`--method web` is refused without it,
  naming the kind and how to re-mint). The registry kind and the stored payload agree after
  every outcome; a failed, cancelled or token-less mint or login leaves the credential file and
  the registry entry unchanged. No token is printed.

OPTIONS
  --passphrase <P>              Passphrase for encrypted accounts.
  --method <native|web>         Re-authentication workflow (default: native).
  --browser-profile <PROFILE>   Agent Browser Profile for `--method web` (default: default).
  --timeout-seconds <SECONDS>   Login timeout in seconds (default: 1800).
  --allow-kind-change           Replace a Claude setup token with a regular Claude login (a
                                rotating, executor-scoped credential). Warns on stderr first.
  --claude-bin <PATH>           Claude Code binary for the setup-token mint and the Claude login.

EXAMPLES
  ah credentials reauth codex-work --method web --browser-profile work-chatgpt
  ah credentials reauth gemini-personal --method web --timeout-seconds 2400
  ah credentials refresh codex-work --mode web --browser-profile work-chatgpt
```

### ah credentials encrypt / decrypt / encrypt-status

```text
ah credentials encrypt <ACCOUNT> [--passphrase <P>] [--json]
ah credentials decrypt <ACCOUNT> [--passphrase <P>] [--json]
ah credentials encrypt-status [ACCOUNT] [--json] [--compact]

DESCRIPTION
  `encrypt` converts a plaintext account to AES-256-GCM using Argon2id-derived key
  (tunables from `credentials.crypto`). Removes the plaintext file after writing encrypted payload.
  `encrypt` refuses an account held by the remote LLM proxy (the proxy cannot open it).
  `decrypt` decrypts an encrypted account back to plaintext and removes the encrypted file.
  `encrypt-status` reports encryption state (`encrypted`/`plaintext`) for all accounts or a specific one.
```

### ah credentials device

```text
ah credentials device list
ah credentials device rename <DEVICE_ID> <NAME>
ah credentials device enroll [--server <NAME|URL>] [--device-name <NAME>] [--passphrase <P>]
                             [--wait <SECONDS>] [--vault-fingerprint <FP>] [--no-pull]
ah credentials device pending [--server <NAME|URL>]
ah credentials device approve <FINGERPRINT> [--server <NAME|URL>] [--passphrase <P>]
ah credentials device revoke <DEVICE_ID> [--passphrase <P>]

DESCRIPTION
  Manage enrolled vault devices. `revoke` removes the device's wrapped UMK and rotates
  the UMK, requiring a passphrase.

  `enroll` joins THIS host to the vault your other machines share (Self-Hosted-Fleet G2):
  it posts a request to the server's blind enrollment relay, prints its fingerprint,
  waits up to `--wait` seconds (default 900) for an approval, then joins, protects the
  vault with a passphrase of this device's own (`--passphrase`, `AH_VAULT_PASSPHRASE` or a
  prompt), unlocks it and pulls (`--no-pull` skips the pull). It needs `ah login` (or a
  catalog server) and no vault on the host; a host that already is a device of one is told
  to use `ah credentials unlock`. A host that holds only a copy of a vault (`vault/umk.json`
  without `vault/this-device.json`, e.g. copied by hand from another device) enrolls into
  **that** vault the same way: a grant of any other vault is refused before anything is
  written, and the join replaces the copied `umk.json` with this device's own wrapping under
  the passphrase given now, keeping the sealed objects, the sync ledger and the registry
  ([Remote-LLM-Proxy-Held-Login-Custody.md § The proxy host's vault device](../Remote-LLM-Proxy-Held-Login-Custody.md#the-proxy-hosts-vault-device),
  Q49). `--vault-fingerprint` pins the vault the grant must come from
  (`device list` shows it; at least 16 hex digits); a grant from another vault is refused
  before anything is written.

  The posted request and its keypair (the private half sealed under the passphrase) are
  saved on the host, so the approval may come after `enroll` stopped waiting: when
  `--wait` runs out the request stays on the server, and running `enroll` again (same
  server, same passphrase) resumes it: it joins at once if the request was approved,
  waits again if it is still pending, and deletes the saved request with a message if
  the server no longer has it (requests expire after one hour, or were removed)
  (Self-Hosted-Fleet.md § 3.6.1).

  `pending` lists the requests waiting for approval with their fingerprints.
  `approve` runs on an enrolled device: it unlocks the vault and wraps its key to the
  pending request whose fingerprint (at least the first 16 hex digits, as the joining
  device shows it) the operator typed. A fingerprint that matches no request, or several,
  approves nothing. There is no auto-approval.

  `list` also prints the vault fingerprint (`vault_fingerprint` with `--json`).
```

### ah credentials unlock-method

```text
ah credentials unlock-method show
ah credentials unlock-method set <auto|password|os-keychain|tpm|passkey> [--passphrase <P>]
ah credentials unlock-method rotate <os-keychain|tpm|passkey> [--passphrase <P>]

DESCRIPTION
  Inspect or change the vault unlock methods. Multiple backends may be co-enrolled so
  any one can unlock the UMK.

  Enrolling or rotating a backend adds a new wrapping of the UMK, so it always
  requires the passphrase (flag → AH_VAULT_PASSPHRASE → prompt).

  `os-keychain` uses the macOS Keychain or the Windows Credential Manager, which
  every build links. On Linux it uses the Secret Service and requires a build with
  the `vault-os-keychain` Cargo feature.
```

### ah credentials unlock / lock

```text
ah credentials unlock [--method <auto|password|os-keychain|tpm|passkey>] [--passphrase <P>] [--remember <DURATION>]
ah credentials lock

DESCRIPTION
  Unlock or lock the local vault session.

VAULT UNLOCK ORDER
  Every command that opens the vault for ordinary use (`unlock --method auto`,
  `sync`/`pull`/`push`, `share`, service credentials, refresh, sealing after
  `mint`/`add`/`import`, launching agents with vault-backed Extensions, and the
  daemon's background sync) unlocks it the same way:

  1. `--passphrase` / `--vault-passphrase`, else a non-empty AH_VAULT_PASSPHRASE,
     else the file AH_VAULT_PASSPHRASE_FILE names (its trailing line terminators
     removed; a missing, unreadable or empty file supplies nothing and the order
     goes on). A passphrase from this step that does not open the vault is an
     error; no later step is tried.
  2. The systemd credential `agent-harbor.vault-passphrase` in
     $CREDENTIALS_DIRECTORY, when that variable is set (Vault-Account-Registry.md,
     Q75). One that is a symlink, readable by group or others, another user's,
     empty or wrong is an error.
  3. The default passphrase file `~/.local/share/agent-harbor/vault-passphrase`,
     only when AH_HOME is unset (CRED-AREQ13: it belongs to the store at the
     default location). One that does not open the vault is skipped silently.
  4. The OS keystore, when `os-keychain` is enrolled and the preferred method is
     not `password` (`unlock-method set password` keeps the enrollment but turns
     this step off). No prompt.
  5. An interactive passphrase prompt, without echo on a terminal
     ([Secret prompts](#secret-prompts)). Without a passphrase on stdin the
     command fails with "no vault passphrase provided". Commands that can proceed
     with a locked vault (push-only sync, sealing after a store) prompt only on
     a terminal; `--dry-run` and `--status` of `sync`/`push`/`pull` and the
     daemon never prompt.

  If the keystore step fails (entry missing, access denied), the command falls
  back to step 5 and, when that fails too, reports both causes.

  Commands that create a new way to decrypt the vault or re-wrap the UMK (`init`,
  `unlock-method set|rotate`, `recovery export|rotate|org-escrow-enable`,
  `device revoke`) and the passphrase-encrypted 2FA factor store (`2fa add-*`)
  always require the passphrase itself: `--passphrase`, AH_VAULT_PASSPHRASE,
  the AH_VAULT_PASSPHRASE_FILE file, else the prompt (steps 2-4 are not used).
  `passphrase change` takes the current passphrase by steps 1-3 and 5
  ([below](#ah-credentials-passphrase-change)).
```

### ah credentials passphrase change

Serves: CRED-AREQ12, CRED-AREQ11
([Credential-Automation.md § Changing the passphrase](../Credential-Automation.md#changing-the-passphrase)).

```text
ah credentials passphrase change [--passphrase <CURRENT>]
                                 [--new-passphrase-file <PATH> | --new-passphrase-stdin] [--json]

DESCRIPTION
  Change the passphrase that protects this device's copy of the vault, on the credential
  store `ah` resolves (`credentials.storage-path`, AH_HOME/credentials, or the default
  location). Everything on the store the current passphrase protects is re-wrapped under the
  new one: the vault key (`vault/umk.json`), this device's keys (`vault/this-device.json`),
  the 2FA factors (`keys/<account>/two-factor/*.enc`) and the registry credentials encrypted
  at rest under the current passphrase (`keys/**/*.enc`: regular files; a symbolic link is
  neither followed nor rewritten). Each `.enc` file keeps its Argon2id cost with a fresh
  salt. The vault key itself, the sealed objects, the vault's identity, the other unlock
  methods (os-keychain, tpm, passkey), the recovery kit and the server are not changed, and
  nothing is uploaded.

  The change is this device's only. Every other device of the vault, and any copy of this
  store's `vault/umk.json` on another host, keeps its own passphrase and keeps working with
  it; run the command on each device whose passphrase should change. A passphrase file that
  several devices read (AH_VAULT_PASSPHRASE_FILE, the default file) opens only the devices
  whose passphrase it holds, so replace it together with the devices that use it.

  The command never writes a passphrase source. When the current passphrase came from
  AH_VAULT_PASSPHRASE, the AH_VAULT_PASSPHRASE_FILE file, the systemd credential or the
  default file, it warns that this source still holds the old passphrase, which no longer
  opens the store (`stale_source` in the JSON).

THE CURRENT PASSPHRASE
  Steps 1, 2, 3 and 5 of the VAULT UNLOCK ORDER (`--passphrase`, AH_VAULT_PASSPHRASE, the
  AH_VAULT_PASSPHRASE_FILE file, the systemd credential, the default file when AH_HOME is
  unset, then the prompt `Vault passphrase: `). The OS keystore is not used: it supplies no
  passphrase. As in the order, a passphrase from steps 1-2 that does not open the store is
  an error (`wrong_current_passphrase`), not a reason to prompt; to type the current
  passphrase while the environment names a file that holds another (for example the new
  one), run the command with that variable unset. The current passphrase is checked before
  the new one is asked for.

THE NEW PASSPHRASE
  Never a command-line argument and never an environment variable.
  - Default, stdin a terminal: the prompt `New vault passphrase: ` and then
    `Repeat the new vault passphrase: `, both without echo (Secret prompts). The two answers
    must be equal.
  - `--new-passphrase-file <PATH>`: the file's contents with the trailing line terminators
    removed, as AH_VAULT_PASSPHRASE_FILE is read. For unattended use (a deployment's secret).
  - `--new-passphrase-stdin`: the first line of stdin, its line terminator removed. Refused
    when stdin is a terminal (use the prompt), and when the current passphrase would also come
    from stdin (supply it by step 1-3).
  The new passphrase must be non-empty valid UTF-8; nothing else is trimmed or required. One
  equal to the current passphrase changes nothing (`unchanged`, exit 0).

ATOMICITY
  The change takes effect entirely or not at all (Credential-Automation.md § Changing the
  passphrase). Every refusal below happens before anything is written. A failure before the
  change commits is rolled back before the command exits (`passphrase_change_failed`); one
  after it, while the old wrappings are removed, is a warning, the status is `changed`, and the
  next `ah` command that reads the store removes them. An interruption (the process killed, the
  host losing power) before the change commits leaves the store opening with the current
  passphrase only, and one after it with the new passphrase only: the next `ah` command that
  reads the store finishes the recovery. A concurrent `passphrase change` on the same store is
  refused (`passphrase_change_in_progress`). Restart a running daemon after the change: it
  still holds the old passphrase.

OPTIONS
  --passphrase <CURRENT>        The current passphrase (step 1 of the VAULT UNLOCK ORDER).
  --new-passphrase-file <PATH>  Read the new passphrase from this file.
  --new-passphrase-stdin        Read the new passphrase from the first line of stdin.
  --json                        Print the report as JSON (also accepted before the subcommand).

OUTPUT
  Text: one line saying the passphrase was changed (or is unchanged), the counts of what was
  re-wrapped, each item left under another passphrase, the stale source if any, and the
  number of other devices of the vault, which keep their passphrases. Prompts and warnings go
  to stderr. No passphrase, key or file content is ever printed.

  --json (stdout):
    {
      "status": "changed" | "unchanged",
      "store": "<credentials directory>",
      "current_source": "flag" | "AH_VAULT_PASSPHRASE" | "AH_VAULT_PASSPHRASE_FILE"
                        | "systemd-credential" | "default-file" | "prompt" | "stdin",
      "new_source": "prompt" | "file" | "stdin",
      "rewrapped": { "vault_key": true, "device_keys": <bool>, "factors": <n>,
                     "encrypted_credentials": <n> },
      "left_unchanged": [ { "path": "<path relative to the store>",
                            "reason": "other_passphrase" } ],
      "stale_source": null | "AH_VAULT_PASSPHRASE" | "AH_VAULT_PASSPHRASE_FILE"
                      | "systemd-credential" | "default-file",
      "other_devices": <n>
    }
  `unchanged` reports zero counts. `device_keys` is false on a host that holds only a copy of
  a vault (no `vault/this-device.json`). `left_unchanged` lists the `.enc` files the current
  passphrase does not open; they stay as they were.

ERRORS (exit 1; the message starts with the code; nothing was changed)
  vault_not_initialized            No `vault/umk.json` on this store.
  enrollment_pending               A device enrollment is posted and unanswered
                                   (`vault/pending-enrollment.json`); finish the
                                   enrollment (`device enroll`) first.
  passphrase_change_in_progress    Another `passphrase change` holds the store's lock.
  vault_passphrase_source_refused  The systemd credential agent-harbor.vault-passphrase is
                                   refused (a symlink, readable by group or others, another
                                   user's) or empty (step 2 of the VAULT UNLOCK ORDER).
  no_vault_passphrase_provided     No current passphrase: no source supplied one and stdin
                                   gave an empty line or end-of-input.
  wrong_current_passphrase         The current passphrase does not open the store.
  new_passphrase_required          No terminal, and neither --new-passphrase-file nor
                                   --new-passphrase-stdin.
  new_passphrase_mismatch          The two answers at the prompt differ.
  empty_new_passphrase             The new passphrase is empty (an empty file, an empty line,
                                   end-of-input, an empty answer at the prompt).
  new_passphrase_unreadable        The --new-passphrase-file file cannot be read, or is not
                                   UTF-8; the message names the path and the error kind,
                                   never the contents.
  new_passphrase_stdin_is_terminal --new-passphrase-stdin with a terminal on stdin.
  stdin_needed_twice               --new-passphrase-stdin while the current passphrase would
                                   also be read from stdin.
  passphrase_change_failed         Reading the store or writing failed (the message names
                                   the file and the error); nothing was written, or the
                                   change was rolled back, and the current passphrase still
                                   opens the store.

EXIT STATUS
  0  changed, or unchanged
  1  one of the errors above; the store opens with the current passphrase only
  2  usage error (an unknown option, both --new-passphrase-file and --new-passphrase-stdin)
```

### ah credentials recovery

```text
ah credentials recovery export [--passphrase <P>]
ah credentials recovery rotate [--passphrase <P>]
ah credentials recovery shard --threshold <K> --of <N> --custodian <LABEL=HEX_PUBLIC_KEY>... [--recovery-key <KEY>]
ah credentials recovery org-escrow-enable --org-id <ID> --org-public <HEX_PUBLIC_KEY> [--passphrase <P>]
ah credentials recovery org-escrow-disable --org-id <ID>
ah credentials recovery status

DESCRIPTION
  Manage zero-knowledge recovery paths: Emergency Kit export/rotation, Shamir shards,
  and opt-in organizational escrow.

  org-escrow-enable wraps the Team Keys the user holds in the named organization's
  teams to that organization's recovery public key. Before it writes anything it
  states that reach and asks for consent: the organization's admin can then open
  that organization's team secrets, and nothing else (not the personal vault, not
  the identity keys, not another organization's teams). org-escrow-disable deletes
  the organization's escrow entry.
```

What escrow wraps is defined in
[Platform-Login-and-Credential-Sync.md § Recovery](../Platform-Login-and-Credential-Sync.md#recovery).

### ah credentials init

```text
ah credentials init [--passphrase <P>] [--device-name <NAME>]

DESCRIPTION
  Create (enroll) a new local vault on this device from a passphrase, wrapping the UMK
  and identity keys and registering this host as the vault's first enrolled device.
```

### ah credentials share / unshare

```text
ah credentials share <ACCOUNT> --team <TEAM> [--refresher <MEMBER>] [--server <SERVER>] [--passphrase <P>]
ah credentials unshare <ACCOUNT> --team <TEAM>

DESCRIPTION
  Share credentials with teams under authorized-refresher provenance. A single-holder
  (rotating) login (a Codex ChatGPT, `grok login`, Claude Code claude.ai or Amp OAuth
  login, an OpenCode OAuth entry, any login recorded `rotating-token`) is refused with
  `single_holder_login_not_distributed` and a non-zero exit, before anything is sealed:
  every member would hold the same refresh token, and the agent each member runs refreshes
  it (Remote-LLM-Proxy Q61). A team-shared copy of one shared before Q61 is never uploaded
  by `push` or `sync` (it is listed under `withheld`).

  WHERE THE SHARED OBJECT TRAVELS
  The hosted platform keeps team objects in a store of the team
  (Platform-Login-and-Credential-Sync.md, "Hosted vault storage"). A self-hosted
  multi-tenant server keeps no team store: its relay keeps each account's objects apart
  (Credential-Minting-and-Sync.md, "The owner of a relay request"), so a shared object
  pushed there reaches only the sharer's own devices, and other members do not receive it.
  On a single-user server every device is the one user's.
```

### ah credentials sync / push / pull

```text
ah credentials sync [--account <ACCOUNT>]... [OPTIONS]
ah credentials push [--account <ACCOUNT>]... [OPTIONS]
ah credentials pull [OPTIONS]

DESCRIPTION
  Synchronize sealed vault objects with a platform or self-hosted server through the
  zero-knowledge blind relay (`/api/v1/vault/objects*`). `push` reconciles local registry
  accounts into the vault and uploads ciphertext; `pull` downloads, verifies, and
  materializes personal envelopes into the local credential registry.

  `push` (and `sync` in the push direction) also seals each Agent Harbor managed browser
  profile (`<AGENT_BROWSER_PROFILES_DIR>/<name>/`, any name `ah browser-profiles create`
  accepts, email-named profiles included) as an `ah-browser-profile-session/v1` object under
  `acct/<name>/browser-profile`; `pull` materializes it back into the same directory on the
  other device. Every managed profile is accounted for in the report: sealed, unchanged,
  "nothing to push" (a warning, for a profile with no cookies), or skipped with its name and
  reason — unreadable or invalid metadata, a `metadata.json` naming another profile than its
  directory, an unreadable cookie database, a vault object id already used by another profile
  name (object ids map `@` and `_` alike), an existing object this device cannot open, or a
  sealing failure. When any profile is skipped, the objects that could be sealed are still
  uploaded, the skipped profiles are listed again on stderr, and the command exits non-zero.

  **Per-credential outcomes.** Every credential a `push`, `pull` or `sync` pass looked at is
  accounted for with its tier, what happened and why. Text output prints a `per-credential
  outcomes:` block, one line per credential (`synced`, `unchanged`, `materialized`, `kept-local`, `removed`,
  `skipped` with the reason, `REFUSED` followed by its dropped items). With `--json` the same data is
  `registry.outcomes[]`, each `{label, tier, status, reason?, dropped?[]}` (`label` is `name/agent`,
  `<profile>/browser-profile`, `<account>/2fa:<label>` or the object id of a service credential;
  `status` is `synced|unchanged|materialized|kept-local|removed|skipped|refused`; `dropped` items are
  `{kind, what, reason}` naming a cookie or origin, never a value), and `registry.refused[]` lists the
  refusals as `label: reason`. A refusal is the policy working, not a failure: it does not make the
  command exit non-zero (a `skipped` browser profile or an unreadable factor store still does).
  Shareable soft credentials (`LongLivedIssuedToken`, `StaticKey`, `Migratable`
  `SessionBundle`) and enrolled hard factors sync by default. A device-bound
  (DBSC) browser session -- a managed profile whose cookies are on a Google or Microsoft login host
  or carry a DBSC marker -- is refused by `push` and `pull` unconditionally, with or without
  `--include-rotating`. Enrolled hard factors (`ah credentials 2fa`) travel as
  `acct/<account>/2fa-<label>` objects; they need the passphrase (`--passphrase`,
  `AH_VAULT_PASSPHRASE`) because the factor store is encrypted under it, and a `local_only` factor is
  never exported. Rotating OAuth tokens (`RotatingToken`, and every single-holder login: a
  held login shape, an OpenCode OAuth entry other than Copilot's) are **never sealed for
  every device** by `mint`, `add`, `import`, `push` or `sync`, on any store, the LLM proxy's
  own included (Q59); `push` skips one ("kept on this device"), and `mint`, `add` and
  `import` on the proxy's store take custody of a holdable one. A copy sealed for every device
  before Q59 is never uploaded again (it is listed under `withheld` in the JSON report; with
  a locked vault every object that may be an agent login is withheld, since its kind is known
  only once opened, while browser profiles and factors still travel; the report then says
  so -- `withheld_locked: true` in the JSON report (`false` when the vault was open), and a
  text report that names the locked vault and does not call the withheld objects rotating
  logins -- in `--dry-run` and `--status` as in a real push)
  and never materialized by `pull` (`refused`, `single_holder_login_not_distributed`, Q60);
  a plain `push` hands it over to the LLM proxy host when there is one. `--include-rotating` never seals
  one for every device: it hands it over to the LLM proxy host (below), and where there is
  no such host of this vault, or the proxy cannot hold the login, it refuses it (`refused`,
  `rotating_login_has_no_custodian`; nothing is sealed or uploaded; the exit status is that
  of the rest of the push), because two holders of one rotating refresh token invalidate
  each other (Q50). A Google login (`agy`, `gemini`) carries a refresh token that does not
  rotate, so it syncs by default, with the OAuth client `import`/`add` recorded in it
  (Q51); on the proxy's credential store `pull` records the client of a pulled Google
  login that has none, from the agent installed there.

  Logins held by the remote LLM proxy
  ([Remote-LLM-Proxy-Held-Login-Custody.md § Sync of held logins](../Remote-LLM-Proxy-Held-Login-Custody.md#sync-of-held-logins)):

  - `push` never uploads a held or retired account. When the server's proxy registration
    (`GET /api/v1/llm-proxy/registration`) names a proxy store of this device's vault, `push`
    hands each Codex ChatGPT and Grok OIDC login over to that store (`--include-rotating`, or
    an account with a copy sealed for every device before Q59): it refuses while an Agent
    Harbor session uses the account, retires the local copies (a native file only after a
    per-file terminal confirmation; otherwise nothing is changed or uploaded and the command
    exits non-zero), and uploads a handover object `handover_<DEVICE_ID>_<object id>` that
    only the proxy host's device can open, plus a tombstone for the account. Run on the
    current holder, this moves custody to a newly registered proxy host.
  - `push` fails with `credential_held_by_llm_proxy`, before anything is sealed or
    uploaded, when the registration's `held_accounts` lists an account this device still
    has as a live copy (only within the proxy's own vault); `pull` retires that copy.
  - `pull` retires the local copies of an account whose vault object is a holder tombstone
    (renamed `.retired-<timestamp>`, `status = "retired"`, nothing deleted; native files are
    reported, never moved) and never materializes a held login. On the proxy host it takes
    custody of a handover object addressed to this device and uploads the tombstones that
    replace it at once.
  - On the LLM proxy's own store, `push --include-rotating` **adopts** each single-holder login
    the proxy can hold that is stored there without a holder record (stored before the store
    was marked, or before Q59): it refuses, changing nothing, when another copy is known
    (`account_in_use`, `encrypted_account`, `credential_held_elsewhere`, `handover_pending`,
    `vault_not_pulled`, `team_shared_copy`, `removed_on_another_device`,
    `proxy_registration_unreadable`, `vault_object_unreadable`); when the vault holds a copy
    sealed for every device it asks on a terminal and without one refuses
    (`adoption_not_confirmed`; declined: `adoption_declined`); then it retires the copies on this
    host, writes the holder record (never the key file), replaces the sealed copy with the holder
    tombstone, uploads it and refreshes the login once. An account already held here (a holder
    record written by hand included) is reported `already-held` and its record is never
    rewritten; problems of the record are reported, and with one the vault object is left as it
    is. `--json` adds `adoption[]` (`{label, outcome: adopted|already-held|refused, reason?,
    message, problems?[], notes?[], tombstone?, verification_failure?}`)
    ([Remote-LLM-Proxy-Held-Login-Custody.md § Adopting a login already in the proxy's store](../Remote-LLM-Proxy-Held-Login-Custody.md#adopting-a-login-already-in-the-proxys-store),
    Q80).

  **The vault as the account registry** (VAR-AREQ1, ✓ phase 1 implemented 2026-10-27;
  [Vault-Account-Credentials.md](../Vault-Account-Credentials.md)): `push` and `sync` also
  record every credential whose secret this device holds as a credential entry
  (`cred/<name>/<agent>/<id>`), its status object (`credstatus/…`, non-reusable credentials
  only; refresh-token hashes, never a token) and the account entry `acct/<name>/<agent>`; a
  single-holder login's account entry keeps the holder-tombstone shape with no secret, so it
  is uploaded even where the login itself never is (`registry.published[]` in the JSON,
  `recorded in the vault` in text). A login the vault cannot record yet is reported with
  why (`account_name_taken`, `identity_assertion_required`, `refresh_token_shared`) and stays
  on this device, used as before. After every pull and push the device's `accounts.toml` is
  recomputed as a view of the vault: accounts whose credentials are all on other devices
  are listed there as metadata entries (no key file; refused for a local launch with
  `credential_held_elsewhere` or `credential_held_by_llm_proxy`), and each account gets
  `[[accounts.credentials]]` and `[accounts.vault]` tables. **`accounts.toml` is rewritten
  when that view changes**, as every other command that changes the registry rewrites it:
  comments and hand-made layout in it are not preserved (the values are), so hand-written
  settings (a holder record, `models`, policy weights) belong in keys, not comments. A pulled
  account entry retires this device's login of the same name only as a copy: a login whose
  refresh token the account records, or, when the identity of either side is unknown, one
  this device's sync ledger traces to a copy sealed for every device before Q59; any other
  is kept and reported (`account_name_taken`, `identity_assertion_required`).

  `--account <ACCOUNT>` (`<agent>:<name>`, or `<name>` for that name under every agent;
  repeatable) limits the push direction to those registry accounts: only they are sealed,
  handed over or adopted, only their objects (and their handover objects) are uploaded, and
  browser profiles and factors are left alone. A value that names no account fails the command
  before anything changes. `--dry-run` and `--status` apply the same limit to what they show
  in the push direction, as pushed, withheld, in conflict or unchanged (they do not preview
  adoption); what the pull direction would pull is shown as without `--account`.

OPTIONS
  --server <NAME|URL>          Server catalog name (`[servers.<name>]`) or raw HTTP(S) URL
  --push                       Push local changes to remote (`sync` only)
  --pull                       Pull remote changes to local (`sync` only)
  --status                     Show local vs remote object versions without transferring (`sync` only)
  --dry-run                    Preview sync/push/pull actions without mutating state
  --passphrase <P>             Passphrase for vault unlock (the VAULT UNLOCK ORDER of `unlock`)
  --include-rotating           Hand rotating OAuth logins over to the LLM proxy host; refused (never sealed for every device) without one; on the proxy's own store, adopt them in place (`sync`, `push`)
  --account <ACCOUNT>          Limit the push direction to this account (`<agent>:<name>` or `<name>`); repeatable (`sync`, `push`)
```

### ah credentials 2fa

```text
ah credentials 2fa add-totp <ACCOUNT> [--label <LABEL>] [--secret <BASE32>] [--vault-passphrase <P>]
ah credentials 2fa add-passkey <ACCOUNT> --rp-id <RP_ID> [--label <LABEL>] [--origin <URL>] [--vault-passphrase <P>]
ah credentials 2fa list <ACCOUNT>
ah credentials 2fa remove <ACCOUNT> <LABEL>

DESCRIPTION
  Enroll and manage per-account unattended-authentication hard factors (TOTP seeds and
  AH-managed login passkeys), sealed under `SecretTier::TwoFactor` and synced across
  authorized executors. Never echoes a TOTP seed, generated code, or private key.
```

### ah credentials enroll

```text
ah credentials enroll --request <REQUEST_ID> [--pages <FILE>] [--totp-key-stdin]
                      [--browser <PATH>] [--headless] [--vault-passphrase <P>]
                      [--server <NAME|URL>] [--slug <SLUG>]
                      [--consent-url <URL>] [--probe-url <URL>] [--json]

DESCRIPTION
  Establish the hard credentials a completed Add-account login request asked for
  (Credential-Automation M17; specs/Hard-Credential-Enrollment-and-Transfer.md § 1.5.1).
  Completing the login on the server keeps the request's enrollment intent and names this
  command; run it on the host that holds the account's Agent Browser Profile and vault.

  passkey        A visible Chromium over the profile (<profile>/browsers/chromium) opens
                 the provider's passkey page; a CDP virtual authenticator is installed only
                 once the page is at the provider origin, the provider's own registration
                 runs, and the new key is sealed as a SoftTokenCredential.
  totp           The provider's authenticator-app setup: the seed (otpauth:// URI or setup
                 key; SHA-1/6/30 only) is sealed first, then confirmed with a code from the
                 sealed copy. --totp-key-stdin seals a pasted setup key instead (unconfirmed).
  email_channel  Registers the account's login mailbox on --server, as
                 `email-forwarding setup --mode manual` does, and prints the address once.
  setup_token    (intent `purpose: mint_issued_token`) Runs the CDP consent mint (M20) last, on the
                 same signed-in profile once the enrollment browser is closed: drives the page at
                 --consent-url, probes the token at --probe-url, stores it as the shared
                 LongLivedIssuedToken account `<account>-token` (linked to the profile) and seals it
                 in the vault. --consent-url (env AH_MINT_CONSENT_URL) is required; no real
                 provider's page is built in. Prints the organization fingerprint, never the token.

  --pages is a JSON page contract with `passkey` {rp_id, origin, url, start?, success,
  failure?, label?, timeout_seconds?} and `totp` {origin, url?, otpauth_uri?, setup_key?,
  code_input, submit, success, failure?, label?, timeout_seconds?} members. --headless is
  accepted only when every page is on a loopback mock. An intent that also asks for a
  long-lived token mint is refused before anything runs without --consent-url. The intent is removed only when every
  requested credential was established; on failure the command exits non-zero and keeps
  the factors still missing for a retry. Never prints a seed, key or code.

  AH_MINT_BROWSER_ARGS (env) adds shell-quoted flags to the enrollment browser and to the
  setup-token mint's browser (for example --no-sandbox in a container); a diagnostic and test
  knob.

  Progress is recorded for the WebUI (`GET /api/v1/login-requests/{id}/enrollment`, factor kinds and
  states only), so the Credentials page shows each credential become "Set up" as this runs.
```

### ah credentials passkey

```text
ah credentials passkey import --source bitwarden --item <ID>... [--json]
ah credentials passkey policy [--json]

DESCRIPTION
  The Passkey Credential Importer (specs/Passkey-Credential-Importer.md). Off by default:
  every subcommand that reads or uses a passkey is refused until the operator's personal
  configuration enables it, and the refusal names the configuration key.

  import   Imports the passkeys of the selected source items into the vault as hard-factor
           credentials. Refused with `passkey_import_disabled` unless
           `credentials.passkey-import.enabled = true`; a refused run starts no source adapter.
           `--source bitwarden` reads each `--item` through the `bw` CLI item query and never
           runs `bw export`.
  policy   Prints the effective policy: whether import is enabled, each provider's
           `credentials.passkey-unattended.<provider>` key, whether the provider is confirmed
           to accept passkey sign-in (`confirmed`) or not assumed to (`not-known`), whether the
           key is effective, and each value ignored because an untrusted configuration layer
           set it.

  Both keys are honoured only from trusted configuration layers. A repository's
  `.agents/config.toml` that sets them is ignored, and every passkey command warns on
  stderr which key and which layer were ignored.

  JSON errors are `{"error": {"code", "message", "configKey"?}}` on stdout, with a non-zero
  exit. No output carries key material.
```

### ah credentials email-forwarding

```text
ah credentials email-forwarding setup <ACCOUNT> --mode manual
    [--provider <gmail|google-workspace|outlook|yahoo|fastmail|proton|other>]
    [--sender-profile <NAME>]... [--copy] [--slug <SLUG>] [--server <NAME|URL>] [--json]
ah credentials email-forwarding setup <ACCOUNT> --mode imap-read --accept-whole-mailbox-read
    --imap-host <HOST> [--imap-port <PORT>] [--imap-tls <implicit|none>] --imap-user <USER>
    --imap-password-file <FILE> [--imap-folder <FOLDER>]... [--sender-profile <NAME>]...
    [--vault-passphrase <P>] [--json]
ah credentials email-forwarding setup <ACCOUNT> --mode playbook --provider <PROVIDER>
    [--via <browser|api>] [--sender-profile <NAME>]... [--browser-profile <NAME>]
    [--gmail-access-token-file <FILE>] [--service-account-key <FILE> --workspace-user <EMAIL>]
    [--microsoft-account <personal|work>]
    [--graph-access-token-file <FILE> | --graph-device-code --graph-client-id <ID>]
    [--proton-accept-e2ee-off]
    [--step-up-timeout-seconds <N>] [--slug <SLUG>] [--server <NAME|URL>] [--json]
ah credentials email-forwarding status [<ACCOUNT>] [--server <NAME|URL>]
ah credentials email-forwarding rotate <ACCOUNT> [--server <NAME|URL>]
ah credentials email-forwarding verify <ACCOUNT> [--account-email <EMAIL>]
    [--sender-profile <NAME>]... [--probe-timeout-seconds <N>] [--negative-window-seconds <N>]
    [--imap-read [--vault-passphrase <P>]] [--server <NAME|URL>] [--json]
ah credentials email-forwarding revoke <ACCOUNT> [--server <NAME|URL>]
ah credentials email-forwarding receive <ACCOUNT> --profile <NAME> [--timeout-seconds <N>] [--reveal] [--server <NAME|URL>]
ah credentials email-forwarding login <ACCOUNT> [--browser-profile <NAME>] [--account-email <EMAIL>]
    [--channel <auto|login-mailbox|imap-read>] [--window-seconds <N>] [--attempts <N>]
    [--step-up-timeout-seconds <N>] [--sign-in-url <URL>] [--vault-passphrase <P>]
    [--server <NAME|URL>] [--json]

DESCRIPTION
  Manage the login mailbox of a credential account: the secret `{slug}.login-<token>` inbound
  address the account's provider login mail is forwarded to, held on a server's owner-scoped
  `/api/v1/login-mailboxes` routes (Inbound Email M3B).

  --server resolves like `ah credentials sync` (a `[servers.<name>]` entry's API key, or the
  session `ah login` stored); without it `setup` uses the platform session's server, and the other
  commands use the server `setup` recorded in the account's metadata (`login-mailbox-server`).

  setup    The account must exist in the local registry. Prints the address once, alone on its
           line; `--json` includes the address. The address is stored nowhere client-side; an
           owner who loses it rotates.
           `--mode manual` (M23 part T2C; Email-Login-Link-Forwarding.md § 6, "Manual forwarding
           with a copyable address and sender filter") prints after the address the recipe for
           the rule: the provider's settings page, the condition and action in that provider's
           labels (taken from its playbook's label table) and numbered steps, ending with "Do not
           forward all mail to this address."; then the `verify` command.
           --provider <P>  gmail, google-workspace, outlook, yahoo, fastmail, proton or other
                          (the default: a generic "sender contains @<domain>" rule that
                          redirects the original message). `other` has no playbook.
           --sender-profile <NAME>
                          The login sender profiles whose domains the rule matches (repeatable;
                          default `claude`); a forwarding-confirmation profile is refused.
           --copy         Also put the address on the clipboard with the terminal's OSC 52
                          sequence, only when stdout is a terminal (otherwise nothing is
                          written and stderr says so); after 60 seconds, or Enter, it is cleared
                          unless the terminal reports other contents. Never the platform
                          clipboard.
           --json         Adds a `filter` object: `provider`, `senderDomains`, `filterText`,
                          `actionText`, `steps`, `settingsUrl` (null for `other`).
           Manual registrations stay `active` (they are not gated; § 6, open decision 4).
           `--mode imap-read --accept-whole-mailbox-read` (part T2C; § 6, "Opt-in IMAP read") is
           NOT least privilege: the app password can read the whole mailbox. Without the flag it
           is refused before anything is stored; at a terminal the risks are printed and the
           operator types the account name. The password is read from --imap-password-file
           (never an argument, never echoed), checked with one LOGIN / LOGOUT and sealed under
           the vault passphrase (--vault-passphrase → AH_VAULT_PASSPHRASE → prompt) as the
           account's local-only factor `imap-app-password` (not synced). --imap-tls implicit
           (the default; port 993) or none (port 143, refused unless --imap-host is a loopback
           address). --imap-folder adds up to two folders besides INBOX. The channel stays
           pending verification until `verify <ACCOUNT> --imap-read`; Agent Harbor then reads
           only while a pending login is open: EXAMINE, `UID SEARCH SINCE … FROM "<domain>"`,
           at most three BODY.PEEK[] fetches per read, DKIM/DMARC and correlation checked, no
           flag changed, an audit of counts only (`imap-read-audit.jsonl`).
           `--mode playbook --provider <PROVIDER>` then configures the sender-scoped rule with a
           shipped playbook (options and status in Email-Login-Link-Forwarding.md § 4, "Tier-1
           Playbook Contract"). `--mode agent-interactive --webmail-url <URL>` (M23 Tier 2 part
           T2A; Email-Login-Link-Forwarding.md § 5, "Tier-2 Interactive Setup Agent Contract")
           validates its options (`--surface desktop` is refused), resolves the setup agent's
           model on the deployment's LLM API proxy (`AH_DEFAULT_LLM_PROVIDER_URL`, the model
           `--llm-model` names or `AH_DEFAULT_LLM_PROVIDER_MODEL`; part T2B) and stops with
           `no-llm-endpoint` before anything is created when no proxy is configured.
           `--mode auto` exits non-zero with "not implemented yet (CM5)".
           --via api      The provider's settings API (Gmail API; Workspace delegation;
                          Microsoft Graph). Yahoo, Fastmail and Proton Mail have none.
           --via browser  The default. The settings UI in a visible browser window: a headed
                          Chromium-family browser (Google Chrome preferred) on the operator's
                          display, which the operator watches and in which they complete
                          sign-in and step-up prompts. There is no option that hides it. The
                          window opens, and must prove it is visible, before the mailbox is
                          created. On success it closes; on a failure at a terminal it stays open
                          until the operator closes it or presses Enter. Without a display the
                          operator can see (only Agent Harbor's nested compositor, or none),
                          setup refuses before anything is created (M23 part A2;
                          Email-Login-Link-Forwarding.md § 4, "Visible-window browser backend").
           --browser-profile <NAME>
                          `--via browser` only. Drive the web-mail in the existing Agent Browser
                          Profile <NAME> (its managed Chromium directory) and keep the session
                          there; `setup` warns that `ah credentials push` seals that session into
                          the vault and syncs it to the operator's other devices. Without it the
                          window uses a throw-away profile, deleted when the window closes; the
                          operator signs in to the web-mail in the window. Never creates a
                          profile, never imports or exports cookies, and refuses a profile that
                          `ah browser` holds.
           --json         One JSON document: the address fields plus a `playbook` object (the
                          report, or `playbook-failed` with the applied changes, the fallbacks
                          offered and the reason). Prompts and progress go to stderr.
           Part B (M23, implemented 2026-10-20; Email-Login-Link-Forwarding.md § 4, "Outlook /
           Microsoft 365 playbook" and "Yahoo Mail playbook"):
           --provider outlook
                          Requires --microsoft-account personal|work. --via browser drives
                          Outlook on the web Settings → Mail → Rules; --via api uses Microsoft
                          Graph and needs either --graph-access-token-file <FILE> (a token with
                          MailboxSettings.ReadWrite, never echoed) or --graph-device-code with
                          --graph-client-id <ID> (device authorization grant; prints Microsoft's
                          verification URL and user code on stderr; no refresh token is
                          requested or stored). Agent Harbor ships no Entra app: --graph-device-code
                          without --graph-client-id is refused. The rule redirects mail whose
                          sender address includes @<profile domain> to the login address.
                          --microsoft-account is refused with any other provider, the Graph
                          options with any other provider, and the Gmail options with Outlook.
           --provider yahoo
                          --via browser only. Configures a per-sender forward only when Yahoo's
                          filter editor offers one that does not need mailbox-wide forwarding;
                          otherwise exits non-zero with sender-scoped-forwarding-unavailable,
                          changes nothing at Yahoo and lists the fallbacks. Until the live
                          verification confirms Yahoo's controls, a production run always ends
                          so (the per-sender path runs against the hermetic mock only).
                          --via api is refused.
           Part B also makes --via browser refuse a window it cannot move onto a connected
           screen, and a browser that a wrapper made headless (window-not-visible), and
           makes `yahoo-forwarding-confirmation` a forwarding-confirmation profile that
           --sender-profile refuses, as it refuses `google-forwarding-confirmation`.
           Part C (M23, implemented 2026-10-20 against hermetic mocks; Email-Login-Link-Forwarding.md
           § 4, "Fastmail playbook" and "Proton Mail playbook"):
           --provider fastmail
                          --via browser only (Fastmail's API tokens reach no rules or Sieve
                          scripts). Drives Settings → Filters & Rules and creates, per profile
                          domain, a rule "From contains @<domain>" → "Send a copy to" the login
                          address. Fastmail documents no confirmation of the destination, so no
                          confirmation mail is awaited. The report notes that the forwarding
                          targets of the account's own addresses (Settings → My email addresses)
                          were not read (`scope.globalForwardingChecked` false).
           --provider proton
                          --via browser only (Proton publishes no settings API), and requires
                          --proton-accept-e2ee-off: Proton turns off end-to-end encryption for
                          mail to and from the forwarded address while a rule forwards it outside
                          Proton. Without the flag, setup refuses before anything is created; the
                          flag is refused with any other provider. With it, the consequence is
                          printed on stderr before the window opens. Drives Settings → Forward and
                          auto-reply → Forward emails: one forwarding rule to the login address
                          whose conditions are "the sender contains @<domain>" (match any), then
                          "Send confirmation email"; the invitation Proton mails to the login
                          address is taken and accepted through the login mailbox
                          (`proton-forwarding-confirmation`, refused by --sender-profile). A free
                          plan (no forwarding) ends with sender-scoped-forwarding-unavailable
                          (reason forwarding-needs-paid-plan) and the fallbacks, nothing changed.
  status   Metadata only (slug, registered and rotated times, the open pending login).
  rotate   Registers a fresh address, unregisters the old one and closes any open pending login;
           prints the new address once.
  verify   (Part T2C; § 6.) Checks a forwarding rule by delivery, after the operator confirms
           at the terminal that the rule forwards only mail from the profile domains (there is
           no read-back): a sign-in mail the operator requests must reach the login mailbox (its
           link is wiped, never followed), and a check mail from another sender must not
           (Tier 2's probes). A `pending-verification` mailbox is then activated (record mode
           `verify`); an `active` one is re-verified without an activation and is not demoted
           when a probe fails (☐ planned: one that the Tier-2 gate activated returns to
           pending). Needs a terminal. --sender-profile (default `claude`),
           --account-email (the check mail's recipient), --probe-timeout-seconds (60-900,
           default 600), --negative-window-seconds (30-1800, default 300). With --imap-read:
           the IMAP read channel's positive probe (the negative probe does not apply), which
           marks it verified. --json prints one document with a `gate` object.
  revoke   Unregisters the address, closes the pending login and deletes the mailbox. Also
           deletes the `imap-app-password` factor of `--mode imap-read` and tells the operator to
           revoke the app password at the provider; an account with only that factor needs no
           server.
  receive  Opens a pending login with a sender profile (`claude`, `openai`, `cursor`,
           `google-forwarding-confirmation`, `yahoo-forwarding-confirmation`,
           `proton-forwarding-confirmation`, or one the server defines), prints its nonce and
           expiry, polls every 2 seconds and closes the login on timeout (default: its window) or
           Ctrl-C. On success prints `consumed` with the sender domain and nonce; the link or code
           only with `--reveal`, and only to stdout. This is the operator path and the manual
           relay for a code-shaped mail or Gmail's forwarding confirmation.
  login    The live Claude email-login driver (M23 / CM5; Email-Login-Link-Forwarding.md § "Claude
           Email-Login Driver (CM5)"): signs the account's Agent Browser Profile (--browser-profile,
           else the account's recorded profile; never a throw-away one) in to claude.ai in a visible
           window. It opens a pending login on the channel (--channel: the login mailbox, or the
           verified IMAP-read inbox; auto picks the one the account has), requests Claude's
           sign-in mail for --account-email (else the profile's login expectation), takes it, opens
           the link in the same browser or enters the code on the requesting page, and confirms
           the signed-in page. A human check pauses for you (--step-up-timeout-seconds); Agent
           Harbor never solves one. --attempts (1-3, default 2) bounds the resends;
           --window-seconds (60-900, default 300) each login's window. --sign-in-url is being removed
           (☐ planned). The session stays in the profile; its metadata records the authenticated
           origin. Never prints the address, the link, the code or a cookie; --json prints the
           report (account, outcome, shape, nonce, senderDomain, attempts, stepUps, channel).
```

### Operational Notes

- Passphrases may be supplied via `--passphrase` or will be prompted from stdin, without echo on a terminal ([Secret prompts](#secret-prompts)).
- Storage precedence: `credentials.storage-path` > `AH_HOME/credentials` > platform config dir; owner-only permissions enforced where supported.
- Temp acquisition directories are cleaned automatically; stale temp dirs older than 24h are pruned opportunistically.

## Planned Changes

- ✓ **Vault passphrase change (CRED-AREQ12):**
  [ah credentials passphrase change](#ah-credentials-passphrase-change) is implemented
  ([`passphrase_change.rs`](../../crates/ah-cli/src/credentials/passphrase_change.rs); the staged
  change, recorded in a journal, and its recovery in
  [`ah-vault`](../../crates/ah-vault/src/passphrase_change.rs);
  [`milestones/2026-11-25-Vault-Passphrase-Handling.milestones.org`](../../milestones/2026-11-25-Vault-Passphrase-Handling.milestones.org),
  VP2). The no-echo [Secret prompts](#secret-prompts) (CRED-AREQ11) are implemented (VP1,
  [`ah-secret-prompt`](../../crates/ah-secret-prompt/src/lib.rs)).
- ☐ **Safari in `ah credentials scan --browsers`:** parse `Cookies.binarycookies` (needs Full
  Disk Access) so Safari profiles appear in the scan; implemented today: Chromium family and
  Firefox family ([ah credentials scan](#ah-credentials-scan)).
- ◐ **Multi-profile browser import and batch onboarding (`ah credentials import --from-browser`, M20):**
  The bulk session import and vault sealing are implemented
  ([ah credentials import --from-browser](#ah-credentials-import---from-browser)): each selected
  `(browser_profile, provider)` pair maps 1:1 to a distinct Agent Harbor account
  (`<provider>-<profile-slug>`) and isolated managed Agent Browser Profile (never clobbering a
  single `default` profile; the Safe Storage key is resolved once per run), the
  decrypted cookies are written into the profile and sealed into the vault, and `sourceBrowserProfile`
  provenance is recorded so `--refresh` re-reads the same source. Batch CLI token minting (`--mint-tokens`: the CDP consent mint per claude profile with the 1-token
  inference probe for account uniqueness) is implemented for `claude`; `codex login` minting and
  automated Claude magic-link email-forwarding setup (`--setup-email-forwarding`) remain planned
  ([Credential-Minting-and-Sync.md § Syncing Existing Browser Profiles and Batch Multi-Account Onboarding](../Credential-Minting-and-Sync.md#syncing-existing-browser-profiles-and-batch-multi-account-onboarding)).
- ◐ **BYO-profile and direct-sync flags on `ah credentials mint` (M20 / CM3):**
  `--browser-profile` and `--profile-dir` (implemented, see [ah credentials mint](#ah-credentials-mint)) drive
  consent in an already-authenticated browser profile via CDP; still planned: `--from-browser
<chrome|chromium|brave|edge>` (a running daily browser) and `--server <NAME|URL>` to push immediately
  ([Credential-Minting-and-Sync.md](../Credential-Minting-and-Sync.md)).
- ☐ **Automated email magic-link forwarding setup (`ah credentials email-forwarding`, M23):**
  ```text
  ah credentials email-forwarding setup [<ACCOUNT> | --all-claude]
    [--mode <auto|playbook|agent-interactive|manual>]
    [--browser-profile <PROFILE>]
  ah credentials email-forwarding status [<ACCOUNT>]
  ah credentials email-forwarding revoke <ACCOUNT>
  ```
  Mints an `InboundAddress` (`{slug}.login-<token>@mail.agent-harbor.com`), opens a
  `ForwardingSetupSession` that auto-consumes the mail provider's forwarding-confirmation email, and
  configures a sender-scoped (`from:mail.anthropic.com`) forwarding rule via Tier-1 shipped
  deterministic playbooks (Consumer Gmail browser-UI + `gmail.settings.basic` API, Google
  Workspace, Outlook/M365, Fastmail, Proton Mail) or Tier-2 interactive agent-driven (`ah browser` +
  `ah desktop`) automation
  ([Email-Login-Link-Forwarding.md § Automated Forwarding Setup Across Email Providers](../Email-Login-Link-Forwarding.md#automated-forwarding-setup-across-email-providers)).
  ✓ The first slice (Inbound Email M3B) — `setup --mode manual`, `status`, `rotate`, `revoke`
  and `receive`, plus revocation by `ah credentials remove` — is implemented; see
  [ah credentials email-forwarding](#ah-credentials-email-forwarding). `--mode playbook` with
  `--via api` (M23 part A) and `--via browser` with `--browser-profile` (M23 part A2) for Gmail
  and Google Workspace are implemented, tested against hermetic mocks; the M23 live verification
  against a real account is pending. `--mode agent-interactive` (Tier 2) is implemented: the
  harness, the gate and the activation (part T2A) and the LLM policy on the deployment's LLM API
  proxy (part T2B), tested hermetically; the live-model evaluation and a run against a real
  web-mail are pending. `--mode auto` and `--all-claude` remain planned
  ([Email-Login-Link-Forwarding.md § Production Login-Mailbox Entry Point](../Email-Login-Link-Forwarding.md#production-login-mailbox-entry-point)).
- ◐ **Single-holder custody for the remote LLM proxy (Q18, revised):** no new subcommand.
  Custody is taken by `add`, `import` and `pull` on the proxy's credential store and a
  login is moved there by `push` from a device of the same vault, as described under
  [add / import](#ah-credentials-add--import), [remove](#ah-credentials-remove--delete) and
  [sync / push / pull](#ah-credentials-sync--push--pull), where `push --include-rotating` on the
  proxy's store also adopts a login stored there without custody (Q80); `list` shows `held` (with the state
  of its last refresh) and `retired` accounts and `status` a held login's state in the
  CREDENTIAL column
  ([Remote-LLM-Proxy-Held-Logins.md](../Remote-LLM-Proxy-Held-Logins.md)).
- ☐ **Vault account registry (approved 2026-10-26, not yet implemented, VAR-AREQ1, decisions Q67-Q79):**

  ```text
  ah credentials retire <ACCOUNT> [--force] [--json]
  ```

  `list` and `status` show every account of the vault on every enrolled device,
  held logins included, with the holder device, whether the proxy serves it,
  the state (`active`, `retired`), the plan, a limit summary and whether the
  secret is on this device; their JSON gains `state`, `distribution`, `holder`,
  `secret_here`, `local_copy`, `holder_state`, `plan`, `limits` and `in_vault`
  (`status`: a `custody` object). `retire` keeps an account listed with no
  secret anywhere; `retire` and `remove` work from any device and ask for
  confirmation on a terminal for a single-holder login held elsewhere
  (`--force` skips it). `--account` on `push` and `sync`, and `push --include-rotating`
  adopting on the LLM proxy's own store, are implemented with today's holder record
  (Q80, [sync / push / pull](#ah-credentials-sync--push--pull)); this design changes what
  adoption writes
  ([Vault-Account-Registry.md](../Vault-Account-Registry.md#cli-presentation-q79)).

- ◐ **Accounts and their credentials (revision approved 2026-10-27, VAR-AREQ2, decisions Q81-Q92; phase 2 implemented 2026-10-27: `retire`, `remove` and `merge` at both levels, `--same-account`, `--device-code`, `[credentials.minting] on-demand-accounts` (the configuration and the decision; the daemon does not start an unattended mint yet), the credential selector of `push`/`sync --account`; phase 3 implemented 2026-10-27: the credential selector of `reauth` and `verify` (both act on a credential on its holder; another device's credential is refused naming its holder), a re-authentication recording the credential's new token family, and `retire` (or `remove` of one credential) while the vault is locked, recorded on the device and applied by its next unlocked `push`, `sync` or background sync (the confirmation is asked when it is recorded, from the device's view of the vault); `login` into an existing account is not yet implemented: `login` stores its capture as vault objects, not as a registry account, so it creates no credential yet and refuses an existing account's name, naming `add` and `mint --device-code`):**

  ```text
  ah credentials retire <ACCOUNT>[/<CREDENTIAL>] [--force] [--json]
  ah credentials remove <ACCOUNT>[/<CREDENTIAL>] [--force] [--json]
  ah credentials add <AGENT> <EXISTING-ACCOUNT> [--same-account]
  ah credentials mint --provider <P> --account <EXISTING-ACCOUNT> [--same-account]
  ah credentials mint --provider codex --account <NAME> --device-code
  ah credentials login --provider <P> --account <EXISTING-ACCOUNT> [--same-account] ...
  ah credentials import <AGENT> <EXISTING-ACCOUNT>
  ah credentials merge <ACCOUNT> --into <ACCOUNT> [--same-account] [--json]
  ```

  An account can have several credentials, one per device that uses it, and `list` and
  `status` show each account with its credentials (label, kind, holder, whether the proxy
  serves it, state, whether the secret is here); their JSON gains a `credentials` array and
  `identity_shared_with` per account in place of Q79's account-level `holder`,
  `holder_state`, `secret_here` and `distribution`. A **credential selector**
  `<agent>:<name>/<credential>` (label or id) names one credential for `retire`, `remove`,
  `reauth`, `verify` and `--account` of `push` and `sync`; an account selector retires or
  removes the account with all its credentials. `add`, `mint` and `login` naming an existing
  account mint a new credential in it after checking the account identity in the new token's
  claims (`account_identity_mismatch`); `--same-account` asserts the identity without a
  terminal when the provider gives none. `import` of a rotating login into an existing account
  asks on a terminal whether it was signed in on this device and is refused without one
  (`import_into_existing_account`). `--device-code` signs in on a device without a browser.
  `merge` joins two accounts the operator confirms are one (never done automatically).
  `[credentials.minting] on-demand-accounts` lets the daemon mint a credential unattended
  where the account's autonomy level allows it
  ([Vault-Account-Credentials-Operations.md](../Vault-Account-Credentials-Operations.md#cli-presentation-q90)).

- ☐ **Standalone transfer bundle `export` and `.ahc` `import` (H4):**
  `ah credentials export --account <ID> [--all] --out <FILE.ahc> [--include-session] [--include-factors] [--include-rotating]`
  and `ah credentials import <FILE.ahc> [--overwrite]`
  ([Hard-Credential-Enrollment-and-Transfer.md](../Hard-Credential-Enrollment-and-Transfer.md)).
- ✓ **Repository-scoped account routing preview, session account affinity, and rate/usage-limit wait-out (`RAR2`–`RAR6`):**

  ```text
  ah credentials resolve [--agent <AGENT>] [--repo <NAME_OR_PATH>...] [--profile <EXECUTION_PROFILE>] [--explain] [--json]
  ```

  - ✓ (`RAR6`) Resolves and explains the effective `allowed-providers`, `allowed-accounts`, matched `[[credentials.routing.rules]]` per layer, and selected account for a repository set or execution profile without starting a session.
  - ✓ (`RAR5`) Session launch commands that run the agent through `ah agent start` (`ah agent start`, the agent launchers `ah claude`, `ah codex`, `ah gemini`, `ah grok`, …, and `ah session new`, which share the launch flags) accept `--wait-out-session-limit-up-to <DURATION>` (or integer minutes `N`; env `AH_CREDENTIALS_WAIT_OUT_SESSION_LIMIT_UP_TO`) to override `credentials.switching.wait-out-session-limit-up-to` (default `15m`) for that session; the value reaches the LLM API proxy's credential switcher with the proxy session. `ah task` has no such flag: daemon-executed tasks run `ah agent start` without `--llm-api-proxy-url`, so they get no managed proxy session and no wait-out; the managed proxy (and with it the wait-out) applies to launches given `--llm-api-proxy-url`, which resolve the value from the flag, the environment and the configuration where they run.
  - ✓ (`RAR6`) `ah session show <ID> [--json]` and `ah execution-profile preview` surface `associated_account`, `associated_provider`, `account_lineage`, `governed_repositories` ($\text{RemainingRepos}(S) \cup \text{HistoryExposedRepos}(S)$), `allowed_providers`, `allowed_accounts`, and any active `rate_limit_wait` state (`reset_at`, `remaining_seconds`, `wait_out_up_to_seconds`)
    ([Credentials-Management.md](../Credentials-Management.md)).

---

[← Back to CLI Overview](README.md)
