## Agent Browser Profiles — Minimal Convention (v0)

### Scope

Defines a shared, cross‑platform convention for storing named browser profiles used by automated agents that require authenticated access to particular websites. A profile represents a persistent browser user data directory plus lightweight metadata that describes login expectations and provenance. This spec’s primary purpose is to make such profiles discoverable by applications while allowing users to transparently know which profile and authentication will be used by the application. The same profile name can be referenced by multiple applications. A default profile is used when none is specified.

#### Motivation

Multiple agentic applications (e.g., a research assistant, an issue triager, and an expense reporter) need to act on behalf of the user across several websites (e.g., `chatgpt.com`, `jira.example.com`, `expense.example.com`). Instead of each app asking the user to log in separately, they discover existing agent browser profiles by matching the sites/username metadata that each profile provides. Typically these apps run using a browser automation framework such as Playwright inside an Electron host. When an expected login is not actually accomplished, the app surfaces the browser viewport to the user via a remote display protocol (CDP screencast or VNC) so the user can complete the login, then resumes and finishes the task — no process restart is required. See the [Browser Automation spec](../Browser-Automation/README.md#user-intervention--remote-display) for details on how remote display works across platforms.

If the app discovers multiple candidate profiles for the same website (for example, different `username` values), our guidance is to ask the user which profile to use for the current task. Applications should communicate profile names clearly and expose options to create new profiles or rename existing ones. Users are expected to become familiar with these profile names, which are reused across applications.

### Base Directory (per‑user)

Profiles live under a single per‑user base directory. It can be overridden by an environment variable; otherwise, standard OS conventions are used.

- Linux: `$XDG_DATA_HOME/agent-browser-profiles` or `$HOME/.local/share/agent-browser-profiles` when `XDG_DATA_HOME` is unset
- macOS: `$HOME/Library/Application Support/agent-browser-profiles`
- Windows: `%APPDATA%\agent-browser-profiles`

Override (highest precedence): `AGENT_BROWSER_PROFILES_DIR`

### Profile Naming and Resolution

- Profile names must be lowercase slugs: `[a-z0-9][a-z0-9-_]{0,62}` (no spaces).
- Reserved name: `default` — used when the caller does not specify a profile.
- Applications should fail fast on invalid names and print the resolved absolute path.

### Directory Layout

```
<AGENT_BROWSER_PROFILES_DIR>/
  <profile-name>/
    metadata.json        # Required metadata (schema v1)
    browsers/            # Playwright persistent context userDataDir
      chromium/
      firefox/
      safari/
      webkit/
    notes.md             # Optional, user-maintained
```

Notes:

- Only `metadata.json` is required by this spec. Subdirectories under `browsers/` are optional and created on demand.
- Data in these directories may contain secrets (cookies, tokens). Store them in user scope; do not commit to VCS.
- Electron-based automation MAY use `<profile>/browsers/chromium` as its `userData` directory, allowing Electron and standalone Playwright sessions to share authentication state for the same profile.

### Metadata File: `metadata.json` (Schema v1, v2)

Format: JSON, UTF‑8. Unknown fields must be ignored for forward compatibility.

```json
{
  "schemaVersion": 1,
  "profileName": "default",
  "description": "Primary automation profile",
  "createdAt": "2025-01-01T12:00:00Z",
  "updatedAt": "2025-01-01T12:00:00Z",
  "createdBy": ["my-app", "v1.2.3"],
  "loginExpectations": [
    {
      "origins": ["https://chatgpt.com"],
      "username": "alice@example.com"
    }
  ]
}
```

Field definitions (v1):

- `schemaVersion` (number): Always `1` for this spec.
- `profileName` (string): Redundant safety for human inspection. Not authoritative for path resolution.
- `description` (string, optional).
- `createdAt` / `updatedAt` (RFC3339 strings): For auditing.
- `createdBy` (array<string>): Application and version that created this profile, e.g., `["app-name", "v1.2.3"]`.
- `loginExpectations` (array): Zero or more per‑site discovery hints. Each entry:
  - `origins` (array<string>): Allowed origins for the site (schemes required).
  - `username` (string): Account identifier expected to be logged in (email, handle, or user ID).
    Applications MAY include additional, application‑specific keys inside `loginExpectations` entries to support their own check mechanisms; such keys are not standardized by this spec.

#### Schema v2 (additive, backward compatible)

v2 adds optional fields used by AH primitives (presence-aware profile
selection, AMPA UI-automation adapter authoring, fingerprint
consistency). Readers must accept v1 files unchanged; writers that
emit v2 set `schemaVersion: 2` and may populate any of the new fields.

```json
{
  "schemaVersion": 2,
  "profileName": "marketing-bot-mastodon",
  "createdAt": "2026-06-07T12:00:00Z",
  "updatedAt": "2026-06-07T12:00:00Z",
  "createdBy": ["ah-bot-manager", "v0.4.0"],
  "loginExpectations": [{ "origins": ["https://mastodon.social"], "username": "@acme_growth" }],

  "authenticatedOrigins": {
    "https://mastodon.social": {
      "lastAuthenticatedAt": "2026-06-07T08:23:11Z",
      "method": "cookie-session",
      "expiresHint": "2026-08-07T08:23:11Z"
    }
  },

  "platformBindings": [
    {
      "platform": "mastodon",
      "instance": "mastodon.social",
      "accountIdentifier": "@acme_growth",
      "displayName": "Acme Growth"
    }
  ],

  "fingerprint": {
    "userAgent": "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 ...",
    "viewport": { "width": 1280, "height": 800 },
    "deviceScaleFactor": 1,
    "locale": "en-US",
    "timezone": "Europe/Berlin",
    "acceptLanguage": "en-US,en;q=0.9",
    "platform": "Linux x86_64"
  },

  "humanCadenceDefaults": {
    "typing": { "preset": "thoughtful", "target_wpm": 65, "jitter": 0.25 },
    "mouse": { "curve": "bezier", "overshoot_rate": 0.05 }
  }
}
```

v2 field definitions:

- `authenticatedOrigins` (object, keys are origin strings): Tracks the
  last successful authentication per origin. Used by automation
  schedulers to decide whether a profile is ready or needs a
  `requestHumanAttention` login handoff. `method` is one of
  `cookie-session`, `oauth-refresh`, or `mfa-cached`. `expiresHint`
  is a best-effort hint; do not rely on it for security decisions.
- `platformBindings` (array): Identifies which third-party
  platform/account this profile represents. Used by the
  [Delegated Agent Layer](../Delegated-Agent-Layer.md) and AMPA
  UI-automation adapters to pick the right profile for a given
  `ampa_adapter_install`. Multiple bindings allowed for profiles that
  host multiple accounts (rare).
- `fingerprint` (object): Stable per-profile browser identity. Stored
  here so it persists across automation invocations (the underlying
  Chromium profile already retains these but reading them from
  metadata avoids a launch). Writers should set on first use and not
  change unless explicitly rotated; randomly varying these between
  sessions is a strong bot signal.
- `humanCadenceDefaults` (object): Default
  [human-cadence options](../Browser-Automation/README.md#human-like-interaction-primitives)
  for `ah.type` / `ah.click` when the script omits per-call options.

Readers must continue to honor v1 files unchanged. A v1→v2 in-place
migration adds the new fields with conservative defaults (no platform
bindings, fingerprint synthesized from the existing user-data-dir);
the migration is idempotent.

### Environment Variables

- `AGENT_BROWSER_PROFILES_DIR`: Absolute path override for the base directory.
- `AGENT_BROWSER_PROFILE`: Default profile name to use when the application does not specify one.

### Security and Portability Notes

- Profile contents may include cookies and tokens protected by OS keychains. Profiles generally do not port across different machines/OSes. Treat them as per‑user, per‑machine.
- Never commit profile directories to source control.
