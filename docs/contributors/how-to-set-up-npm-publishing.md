# How to Set Up npm Publishing for `@agent-harbor/rest-client`

This guide walks a release administrator through everything needed to publish the
TypeScript REST client SDK (`@agent-harbor/rest-client`) to the public npm registry
from CI.

**Audience:** Team admins and release engineers setting up the publish pipeline.
For the overall release flow see the
[Release Checklist](../Release-Checklist.md) and
[Linux package signing](./how-to-set-up-linux-package-signing.md).

## Overview

The package is published by the **`publish-rest-client.yml`** workflow that lives in
the **public** mirror repo (`agent-harbor/agent-harbor-public`). It fires on `v*` tag
pushes (the tag is created in the mirror when the release lands there), builds
`packages/rest-client/`, and runs `npm publish --provenance --access public`.

`@agent-harbor/rest-client` is **org-scoped**, so the npm organization **`agent-harbor`**
must exist and own the scope. Publishing requires one of two authentication methods:

| Method                                        | Secret(s)   | Pros                                                                             | Status                                                                   |
| --------------------------------------------- | ----------- | -------------------------------------------------------------------------------- | ------------------------------------------------------------------------ |
| **Trusted Publishing (OIDC)** — _recommended_ | none        | No long-lived secret; short-lived per-run credential; provenance built in        | GA since 2025-07-31                                                      |
| **Granular Access Token** (`NPM_TOKEN`)       | `NPM_TOKEN` | Simple; matches the metacraft-labs convention (`NPM_TOKEN` + `environment: npm`) | Supported; classic tokens are being removed — use _granular_ tokens only |

Both require the workflow to have `permissions: id-token: write` (already set) — OIDC
uses it to authenticate, and `--provenance` uses it to sign the provenance attestation.

```
 One-time setup (administrator)
┌──────────────────────────────────────────────────────────────────────────────┐
│ npm account + 2FA  →  create `agent-harbor` org  →  bootstrap publish v0.0.x  │
│                                                       (creates the package)     │
│                                                            │                    │
│                          ┌─────────────────────────────────┴───────────────┐  │
│                  (recommended) Trusted Publisher        (fallback) NPM_TOKEN  │  │
│                  configure on npmjs.com → repo/         create granular token │  │
│                  workflow/environment                  → GitHub secret        │  │
└──────────────────────────────────────────────────────────────────────────────┘
```

## Prerequisites

| Requirement                                        | Notes                                                                                             |
| -------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| An npm account                                     | Use a **shared/role account** (e.g. `npm@agent-harbor.com`), not a personal one, as the org owner |
| Authenticator app (TOTP)                           | npm now requires 2FA for publishing                                                               |
| GitHub admin on `agent-harbor/agent-harbor-public` | To set the secret / environment                                                                   |
| Node ≥ 20 and npm ≥ 11.5.1                         | Trusted publishing needs npm 11.5.1+ (Node 20 ships npm 10.x — upgrade in CI)                     |

---

## Part A — npm account + organization (one-time, both methods)

### Step 1 — Create the npm account and enable 2FA

1. Sign up at <https://www.npmjs.com/signup> with the shared role email
   (`npm@agent-harbor.com`). Keep the credentials in the team password manager.
2. Enable two-factor authentication: **Account → Two-Factor Authentication →
   Enable 2FA → "Authorization and writes"**. Store the TOTP seed + recovery codes
   in the password manager. 2FA is mandatory for publishing.

### Step 2 — Create the `agent-harbor` organization (owns the `@agent-harbor` scope)

1. <https://www.npmjs.com/org/create> → organization name **`agent-harbor`**
   (free "Unlimited public packages" plan).
2. This reserves the `@agent-harbor` scope so `@agent-harbor/rest-client` can be
   published publicly.

### Step 3 — Bootstrap the first publish (creates the package)

A package must exist before a Trusted Publisher can be attached to it, so publish
one version manually from a trusted workstation. Use the `just` target:

```bash
npm login                                   # as an `agent-harbor` org member
just publish-rest-client-bootstrap          # builds + npm publish --access public
# or pass the 2FA code non-interactively:
just publish-rest-client-bootstrap --otp=123456
```

This publishes a **throwaway `0.0.0` under the `bootstrap` dist-tag**, not `latest`.
npm versions are **immutable** — a published version can never be overwritten — so the
bootstrap deliberately uses a version that real releases will never reuse and a tag that
`npm install` never resolves to. Real releases (`scripts/bump-version.sh`) publish proper
versions to `latest`; users never get `0.0.0`. The recipe publishes from a standalone
temp copy (npm can't run inside the yarn-berry workspace), so your source tree is
untouched.

> `--access public` is applied automatically (scoped packages default to **private**).
> Verify at <https://www.npmjs.com/package/@agent-harbor/rest-client> (it'll show under
> the `bootstrap` tag). After the first real CI release you may optionally
> `npm deprecate @agent-harbor/rest-client@0.0.0 "bootstrap placeholder"`.
> This manual publish is the _only_ time a credential is needed — afterwards CI uses
> OIDC (Part B).

---

## Part B — Trusted Publishing (recommended; no secret to manage)

### Step 4 — Configure the Trusted Publisher on npmjs.com

On the package page → **Settings → Trusted Publisher → GitHub Actions**, enter:

| Field                | Value                                       |
| -------------------- | ------------------------------------------- |
| Organization or user | `agent-harbor`                              |
| Repository           | `agent-harbor-public`                       |
| Workflow filename    | `publish-rest-client.yml`                   |
| Environment          | `npm` (optional but recommended; see below) |

### Step 5 — Workflow (already wired for OIDC)

`publish-rest-client.yml` is **already configured for trusted publishing** — no edits
needed. It has `permissions: id-token: write`, an `npm install -g npm@latest` step
(OIDC needs npm ≥ 11.5.1), and `npm publish --provenance --access public` with **no
`NODE_AUTH_TOKEN`**. Once the Trusted Publisher (Step 4) is configured, npm
authenticates via the OIDC token. **No `NPM_TOKEN` secret is needed.**

A `404` on publish almost always means the run did not match the trusted-publisher
config (wrong repo, workflow filename, or environment).

---

## Part C — Granular Access Token fallback (`NPM_TOKEN`)

> The CI workflow currently uses **OIDC (Part B)** and does **not** read `NPM_TOKEN`.
> Using this path means reverting the workflow: re-add `NODE_AUTH_TOKEN: ${{ secrets.NPM_TOKEN }}`
> to the `Publish` step. Keep this only as a documented backup.

Use this if you must fall back to a token. **Do not create a classic "Automation"
token** — those are being removed; use a _granular_ token.

### Step 4′ — Create a granular access token

**Account → Access Tokens → Generate New Token → Granular Access Token:**

| Setting             | Value                                                            |
| ------------------- | ---------------------------------------------------------------- |
| Expiration          | ≤ 90 days (set a calendar reminder to rotate)                    |
| Packages and scopes | **Read and write**, restricted to the `@agent-harbor` scope      |
| Organizations       | `agent-harbor` (read/write if the workflow manages org settings) |
| Bypass 2FA          | **Enabled** (required so CI is not blocked by a 2FA prompt)      |

Copy the token (`npm_…`) — it is shown once.

### Step 5′ — Store it as a GitHub secret (convention: `NPM_TOKEN`, `npm` environment)

Match the metacraft-labs convention — a repo **Environment** named `npm` holding the
secret, so the token is gated to the publish job:

```bash
# Create the environment (UI: Settings → Environments → New environment → "npm"),
# then set the secret scoped to it:
gh secret set NPM_TOKEN \
  --repo agent-harbor/agent-harbor-public \
  --env npm \
  --body "npm_xxxxxxxxxxxxxxxxxxxx"
```

Then add `NODE_AUTH_TOKEN: ${{ secrets.NPM_TOKEN }}` to the `Publish` step (the `publish` job
already runs in the `npm` environment, so the env-scoped secret resolves). Once OIDC works again,
remove that line, delete the secret and revoke the token.

---

## Verification

1. Push a release tag to the mirror (or run the workflow via `workflow_dispatch` if a
   manual trigger is added) and watch **Actions → Publish REST Client to npm**.
2. Confirm the tag's version was published: `npm view @agent-harbor/rest-client@<version> version`
   prints `<version>` (the tag without its `v`).
3. Confirm provenance: the package page shows a green **"Provenance"** badge linking
   back to the GitHub Actions run.

## Maintenance notes

- **Trusted publishing** has nothing to rotate — prefer it.
- **Granular tokens** expire (≤ 90 days here). Rotate before expiry; a stale token
  surfaces as `E403`/`ENEEDAUTH` on publish.
- **Classic tokens are being removed** by npm — never create one; migrate any that
  exist to granular tokens or OIDC.
- `npm publish --provenance` requires `id-token: write` (already set) and a public
  package; it attaches a signed build-provenance attestation.

## References

- [Trusted publishing for npm packages — npm Docs](https://docs.npmjs.com/trusted-publishers/)
- [npm trusted publishing with OIDC is GA — GitHub Changelog (2025-07-31)](https://github.blog/changelog/2025-07-31-npm-trusted-publishing-with-oidc-is-generally-available/)
- [Strengthening npm security: authentication & token changes — GitHub Changelog (2025-09-29)](https://github.blog/changelog/2025-09-29-strengthening-npm-security-important-changes-to-authentication-and-token-management/)
- [Creating and publishing scoped public packages — npm Docs](https://docs.npmjs.com/creating-and-publishing-scoped-public-packages)
- [Requiring 2FA for package publishing — npm Docs](https://docs.npmjs.com/requiring-2fa-for-package-publishing-and-settings-modification/)
