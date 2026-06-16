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
| Packages      | Read and write   | `release.yml` pushes `ghcr.io/agent-harbor/agent-harbor-public` images    |
| Metadata      | Read (mandatory) | always required                                                           |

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

## Which workflows use it

All run in the source repo and target `agent-harbor-public`:

| Workflow                                                                      | Action                                                      |
| ----------------------------------------------------------------------------- | ----------------------------------------------------------- |
| `release.yml`                                                                 | create the public GitHub release; push image to public GHCR |
| `sync-ahlib.yml`, `sync-docs.yml`, `sync-rest-client.yml`, `sync-openapi.yml` | push synced content to the mirror                           |
| `update-public-submodule.yml`                                                 | read the mirror, open a PR bumping the submodule            |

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
- **GHCR `denied`** — add **Packages: Read and write** and reinstall.
- **Token can't see `agent-harbor-public`** — re-run _Install App_ and add that repo.

## References

- [actions/create-github-app-token](https://github.com/actions/create-github-app-token)
- [Authenticating with a GitHub App in Actions](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/making-authenticated-api-requests-with-a-github-app-in-a-github-actions-workflow)
