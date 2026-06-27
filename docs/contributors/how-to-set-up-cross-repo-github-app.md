# How to Set Up the Cross-Repo CI GitHub App

This guide explains how to configure the **CI Token Provider** GitHub App that lets
CI in the private source repo (`agent-harbor/agent-harbor`) act on the public mirror
(`agent-harbor/agent-harbor-public`) — publishing releases, pushing container images,
syncing content, and bumping the submodule pointer — **without a long-lived PAT**.

**Audience:** Team admins and release engineers.
Related: [npm publishing](./how-to-set-up-npm-publishing.md),
[Linux package signing](./how-to-set-up-linux-package-signing.md).

## Why a GitHub App (not a PAT)

`GITHUB_TOKEN` is scoped to the repo a workflow runs in, so it can't write to a
_different_ repo — even in the same org. The two options are a Personal Access Token
(owned by a person, expires, broad) or a **GitHub App** (org-owned, least-privilege,
short-lived per-run tokens). We use an App, matching the metacraft-labs convention.

The workflows mint a token at run time with
[`actions/create-github-app-token`](https://github.com/actions/create-github-app-token):

```yaml
- name: Generate cross-repo token
  id: app-token
  uses: actions/create-github-app-token@v1
  with:
    app-id: ${{ secrets.CI_TOKEN_PROVIDER_APP_ID }}
    private-key: ${{ secrets.CI_TOKEN_PROVIDER_PRIVATE_KEY }}
    owner: agent-harbor # token covers all repos the App is installed on
# …later steps use ${{ steps.app-token.outputs.token }}
```

The token lives only for the job and is scoped to the App's installed repos +
permissions.

## Convention (secret names)

| Secret                          | Where                                     | Value                                                       |
| ------------------------------- | ----------------------------------------- | ----------------------------------------------------------- |
| `CI_TOKEN_PROVIDER_APP_ID`      | `agent-harbor/agent-harbor` (source repo) | the App's numeric **App ID**                                |
| `CI_TOKEN_PROVIDER_PRIVATE_KEY` | `agent-harbor/agent-harbor` (source repo) | the App's generated **private key** (`.pem`, full contents) |

> These are repo-level secrets on the **source** repo, because that is where
> `release.yml`, `sync-*.yml`, and `update-public-submodule.yml` run. (App IDs are not
> secret, but we store both as secrets to match the convention.)

## Required App permissions

Set these **Repository permissions** on the App (Settings → the App → Permissions):

| Permission    | Level            | Used by                                                                   |
| ------------- | ---------------- | ------------------------------------------------------------------------- |
| Contents      | Read and write   | sync push to `-public`; `gh release create`; submodule checkout/PR branch |
| Pull requests | Read and write   | `update-public-submodule.yml` opens a PR on the source repo               |
| Metadata      | Read (mandatory) | always required                                                           |

> **Packages is intentionally NOT in this table.** The App does not push container
> images — GitHub Apps cannot authenticate to `ghcr.io` at all. The public image is the
> existing `ghcr.io/<org>/agent-harbor` package made public; no Packages credential is
> involved (see [Step 5](#step-5--the-public-container-image-no-token-no-separate-package)).
> Granting the App _Packages_ does no harm but buys nothing.

The App must be **installed on the `agent-harbor` org** with access to **both**
`agent-harbor` and `agent-harbor-public`.

## Setup

> You said an App already exists for Agent Harbor and
> `CI_TOKEN_PROVIDER_PRIVATE_KEY` is set — in that case you only need
> **Step 4** (add the missing `CI_TOKEN_PROVIDER_APP_ID`) plus a permissions/install
> check (Steps 2–3).

### Step 1 — Create the App (skip if it exists)

Org **Settings → Developer settings → GitHub Apps → New GitHub App**:

- **Name:** e.g. `agent-harbor CI Token Provider`
- **Homepage URL:** `https://github.com/agent-harbor`
- **Webhook:** uncheck _Active_ (not needed)
- **Permissions:** set those in the table above
- Create the App, then **Generate a private key** — a `.pem` downloads (store it in the
  team password manager).
- Note the **App ID** shown on the App's page.

### Step 2 — Verify permissions

If the App predates this guide, confirm it has **Contents**, **Pull requests**, and
**Packages** at _Read and write_ (add Packages if missing — it's needed for GHCR).
Changing permissions may require re-accepting the request on the installation.

### Step 3 — Install on the org with both repos

App page → **Install App → agent-harbor org** → _Only select repositories_ →
select **`agent-harbor`** and **`agent-harbor-public`**.

### Step 4 — Set the secrets on the source repo

```bash
# App ID (currently missing):
gh secret set CI_TOKEN_PROVIDER_APP_ID \
  --repo agent-harbor/agent-harbor --body "1234567"

# Private key (already set; only if rotating) — pass the .pem file:
gh secret set CI_TOKEN_PROVIDER_PRIVATE_KEY \
  --repo agent-harbor/agent-harbor < path/to/app-private-key.pem
```

### Step 5 — The public container image (no token, no separate package)

> Applies at the public launch and when **forking the codebase to a new org**.

**There is no separate `agent-harbor-public` container image, and no Packages credential.**
The public image is the **same** package the release already pushes to
`ghcr.io/<org>/agent-harbor` with the workflow's ephemeral `GITHUB_TOKEN` (the "Push to
GHCR" step in `release.yml`). GHCR **package visibility is independent of repository
visibility**, so publishing it is a one-time **visibility flip on that package**, not a
push to a second namespace.

Why not push to a `-public` package via the App or a PAT:

- GitHub Apps **cannot authenticate to `ghcr.io` at all** — an App installation token can
  neither read nor write Packages, even with _Packages: Read and write_ (platform
  limitation, confirmed 2026; [community #171423](https://github.com/orgs/community/discussions/171423),
  [#26274](https://github.com/orgs/community/discussions/26274)). Symptom if something
  still tries: `installation not allowed to {Create,Write} organization package`.
- A cross-repo `GITHUB_TOKEN` can't reach another repo's package, so the only alternative
  is a long-lived **PAT** — a stored, expiring secret we deliberately avoid.

Publishing it (Phase C — "go public"):

```bash
# Make the existing image package public. UI:
#   https://github.com/orgs/<org>/packages/container/agent-harbor/settings
#   → Danger Zone → Change visibility → Public
# Then anyone can: docker pull ghcr.io/<org>/agent-harbor:<version>
```

Until then the package stays **private** (internal users still pull it with their own
token). No per-release action is ever needed — every release's "Push to GHCR" step keeps
it current via `GITHUB_TOKEN`. The image's `org.opencontainers.image.source` label
(`nix/sc28-devcontainer-images.nix`) sets the repo the package page links to.

## Which workflows use it

All run in the source repo and target `agent-harbor-public`:

| Workflow                                                                      | Action                                                                                                                                                                                                                            |
| ----------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `release.yml`                                                                 | create the public GitHub release (App). The container image is **not** pushed cross-repo — it's the `ghcr.io/<org>/agent-harbor` package made public ([Step 5](#step-5--the-public-container-image-no-token-no-separate-package)) |
| `sync-ahlib.yml`, `sync-docs.yml`, `sync-rest-client.yml`, `sync-openapi.yml` | push synced content to the mirror                                                                                                                                                                                                 |
| `update-public-submodule.yml`                                                 | read the mirror, open a PR bumping the submodule                                                                                                                                                                                  |

All are gated by the `ENABLE_PUBLIC_RELEASE` variable.

## Verification

1. With `ENABLE_PUBLIC_RELEASE=true` and the two secrets set, manually run a sync
   workflow (`Actions → Sync ah-lib → Run workflow`).
2. The **Generate cross-repo token** step should succeed (a failure here means a bad
   App ID / key or the App isn't installed on the target repo).
3. The push/PR to `agent-harbor-public` should succeed.

## Troubleshooting

- **`Error: failed to get installation … Not Found`** — the App isn't installed on the
  `owner` org, or not granted the target repo.
- **`Resource not accessible by integration`** — the App is missing a permission
  (e.g. Packages for GHCR, or Pull requests for the submodule PR).
- **GHCR `denied` / `installation not allowed to {Create,Write} organization package`** —
  something is trying to push the container image with the **App token**, which can never
  authenticate to GHCR. There is no separate public image push: the public image is the
  `ghcr.io/<org>/agent-harbor` package (pushed by `GITHUB_TOKEN`) made public — see
  [Step 5](#step-5--the-public-container-image-no-token-no-separate-package). Linking a
  package or granting Actions access does **not** help an App token.
- **Token can't see `agent-harbor-public`** (App API calls) — re-run _Install App_ and add
  that repo.

## References

- [actions/create-github-app-token](https://github.com/actions/create-github-app-token)
- [Authenticating with a GitHub App in Actions](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/making-authenticated-api-requests-with-a-github-app-in-a-github-actions-workflow)
