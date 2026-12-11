<!-- cspell:words SAPISID -->

# Agent Browser Profile Baseline

This document records the known-good state of the Agent Browser Profiles on the maintainer's workstation as of the date below. It is the reference that the M0 milestone of [AH-Browser.milestones.org](../../milestones/Browser-Automation/AH-Browser.milestones.org) was established against, and the input to `just check-browser-profiles`.

**Last verified:** 2026-06-01
**Verified by:** Interactive login flow through `ah browser-profiles login --profile <P> --services <SVC>` plus visual confirmation of the signed-in landing page.

## Active profiles

Nine profiles intended for production automation. Each is bound to one account (identified by email) and one primary service. Several profiles incidentally carry cookies for additional services because of Google SSO — those are listed under "Extras" but should not be relied on as the canonical surface for the extra service.

| Profile                | Primary service | Account email               | Status (2026-06-01)          | Extras                                       |
| ---------------------- | --------------- | --------------------------- | ---------------------------- | -------------------------------------------- |
| `claude-main`          | Claude          | <zahary@gmail.com>          | ✅ Signed in                 | Gemini (via Google SSO during Claude login)  |
| `claude-metacraft`     | Claude          | <zahary@metacraft-labs.com> | ✅ Signed in                 | Gemini (via Google SSO during Claude login)  |
| `claude-agent-harbor`  | Claude          | <zahary@agent-harbor.com>   | ✅ Signed in                 | Gemini (via Google SSO during Claude login)  |
| `chatgpt-main`         | ChatGPT         | <zahary@gmail.com>          | ✅ Signed in                 | Gemini (via Google SSO during ChatGPT login) |
| `chatgpt-blocksense`   | ChatGPT         | <zahary@blocksense.network> | ✅ Signed in                 | —                                            |
| `chatgpt-agent-harbor` | ChatGPT         | <zahary@agent-harbor.com>   | ✅ Signed in                 | —                                            |
| `gemini-main`          | Gemini          | <zahary@gmail.com>          | ✅ Signed in                 | —                                            |
| `gemini-metacraft`     | Gemini          | <zahary@metacraft-labs.com> | ✅ Signed in (heuristic gap) | —                                            |
| `gemini-agent-harbor`  | Gemini          | <zahary@agent-harbor.com>   | ✅ Signed in (heuristic gap) | —                                            |

### Heuristic gaps to be aware of

`ah browser-profiles show` reports cookie status per service using a consumer-Google-account cookie family (`SID`, `SAPISID`, `__Secure-1PSID`, ...) on `.google.com`. Two known false negatives showed up during the M0 baseline:

1. **Workspace Google accounts** authenticate via `__Host-GAPS` on `accounts.google.com` plus per-app session state. The Gemini Workspace flow does not set the consumer cookie family, so `ah browser-profiles show` flags `gemini-metacraft` and `gemini-agent-harbor` as **no session cookies** even though the user is on the signed-in `gemini.google.com` home page. Raw cookies for `.gemini.google.com` are present (4 entries each, observed during M0).

2. **ChatGPT first-login attempts** can return without setting the session cookie even though the OpenAI auth surface (`auth.openai.com`, `chatgpt.com`, `sentinel.openai.com`) is fully populated. A retry typically captures the session cleanly. Observed once with `chatgpt-blocksense`.

Both are cookie-heuristic gaps of `ah browser-profiles show`. Whether a profile is signed in, and as which account, is decided by the provider's `verifyLogin` ([Agent-Browser-Profiles.md § The expected account](../../specs/Agent-Browsers/Agent-Browser-Profiles.md#login-acquisition-workflow)); `ah browser doctor` checks that the profile and its browser work, not the login.

## Legacy / edge profiles

Four profiles predate the M0 baseline and are not in the production rotation. They are listed here so contributors don't trip over them.

| Profile            | Status                                                                                                                                                                                      | Disposition                                                                                                                            |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| `blocksense`       | "Direct reference to system Chromium profile" — no cookie database under `<profile>/browsers/chromium/Default/Cookies`. `show` reports "no cookie database" rather than per-service checks. | Leave in place; do not use for automation.                                                                                             |
| `default`          | System Chromium symlink. Only Grok cookies are present (legacy).                                                                                                                            | Leave in place; do not use for automation that is not specifically Grok.                                                               |
| `dev-all-services` | Pre-baseline consolidated profile with Gemini + Grok.                                                                                                                                       | Leave in place but treat as a tertiary fallback only. The dedicated `gemini-*` and (future) `grok-*` profiles are the primary surface. |
| `grok-main`        | Created in January but never logged in. Empty cookie DB.                                                                                                                                    | Either complete a Grok login when Grok adapter work begins (currently outside M5 scope), or delete during a future cleanup.            |

Grok is intentionally out of scope for the M5 usage-limit adapter prioritisation. If Grok adapter support is added later, `grok-main` should be logged in via `ah browser-profiles login --profile grok-main --services grok` and added to the active table above.

## How to use this baseline

### Quick check

```bash
just check-browser-profiles
```

This re-runs `ah browser-profiles show` for every profile listed by `ah browser-profiles list` and prints the per-service cookie status. Cookies show that a session exists, not which account it belongs to. Cross-reference the output against the "Active profiles" table above:

- **All ✅ in this doc but the heuristic gap rows show ✗ in `show`**: expected — known limitation noted above.
- **A row that should be ✅ but the heuristic says ✗ for everything**: cookies probably expired. Re-run `ah browser-profiles login --profile <P> --services <PRIMARY>`, then confirm the account as in step 5 of [Adding a new profile](#adding-a-new-profile): an SSO account picker can sign the profile in to another account, and the cookie status does not show it.
- **A row that should be ✅ but the profile is missing from `list`**: someone removed it. Re-create with `ah browser-profiles create <NAME>` and log in.
- **An unexpected profile in `list` that is not in this doc**: someone added it; either update this doc or delete the profile.

### Adding a new profile

1. Decide on the slug name. Convention: `<service>-<account-tag>`, where `<account-tag>` is the org or user identifier (e.g. `claude-metacraft`, `gemini-agent-harbor`).
2. `ah browser-profiles create <name>`.
3. `ah browser-profiles login --profile <name> --services <primary-service>`. Complete the sign-in in the surfaced browser window.
4. Verify cookies with `ah browser-profiles show <name>`. Heuristic gaps may apply (see above) — confirm visually in the surfaced window if the cookie check is ambiguous.
5. Confirm the account. `ah browser-profiles --json show <name>` lists, under `login_expectations`, the `username` the profile is bound to for the service: the account of its first verified login ([Agent-Browser-Profiles.md § The expected account](../../specs/Agent-Browsers/Agent-Browser-Profiles.md#login-acquisition-workflow)). It must be the account the slug names. A profile bound to another account (an SSO picker that chose a personal account, say) is deleted and created again, never added to the rotation.
6. Add a row to the "Active profiles" table and update **Last verified**. Commit.

### Re-verifying the full baseline

This is a manual interactive task; run it whenever a major event affects sessions (long absence, OAuth token churn, OS upgrades that wipe Chromium state):

```bash
for p in claude-main claude-metacraft claude-agent-harbor \
         chatgpt-main chatgpt-blocksense chatgpt-agent-harbor \
         gemini-main gemini-metacraft gemini-agent-harbor; do
    echo "=== $p ==="
    ah browser-profiles show "$p" | grep -E 'Service cookies|✓|✗'
done
```

Then confirm each profile's account as in step 5 of [Adding a new profile](#adding-a-new-profile) before updating **Last verified**.

## Source files referenced

- [`milestones/Browser-Automation/AH-Browser.milestones.org`](../../milestones/Browser-Automation/AH-Browser.milestones.org) — milestone plan; M0 is this baseline.
- [`specs/Browser-Automation/Browser-Command.md`](../../specs/Browser-Automation/Browser-Command.md) — `ah browser doctor` contract (M2).
- [`specs/Agent-Browsers/Agent-Browser-Profiles.md`](../../specs/Agent-Browsers/Agent-Browser-Profiles.md) — profile directory layout and metadata schema.
- `crates/ah-cli/src/browser_profiles/commands.rs` — current implementation of the `ah browser-profiles` subcommands, including the cookie heuristic.
