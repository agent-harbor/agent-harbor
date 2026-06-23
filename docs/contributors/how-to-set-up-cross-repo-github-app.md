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
> images — GitHub Apps cannot authenticate to `ghcr.io` (see [Step 5](#step-5--the-public-ghcr-push-needs-a-pat-the-app-cant-do-ghcr)). The
> public GHCR push uses a separate PAT (`PUBLIC_GHCR_PAT`). Granting the App _Packages_
> does no harm but buys nothing.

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

### Step 5 — The public GHCR push needs a PAT (the App can't do GHCR)

> Required on the first public release and when **forking the codebase to a new org**.

**The App cannot push container images.** This is the one cross-repo operation the CI
Token Provider App does **not** handle. GitHub Apps **cannot authenticate to `ghcr.io` at
all** — an App installation token can neither read nor write Packages, even with
_Packages: Read and write_ (confirmed platform limitation as of 2026; see
[community discussion #171423](https://github.com/orgs/community/discussions/171423) and
[#26274](https://github.com/orgs/community/discussions/26274)). Only a workflow
`GITHUB_TOKEN` (same-repo only) or a **Personal Access Token** can push to GHCR. Because
the public push is cross-repo (`agent-harbor` → `agent-harbor-public`), `GITHUB_TOKEN` is
out, so `release.yml`'s "Push to public GHCR" step authenticates with a **classic PAT**.

Symptoms if this is misconfigured: the step fails with
`installation not allowed to Create organization package` (package missing) or
`installation not allowed to Write organization package` (App token used — it can never
work, regardless of package linkage or Actions-access settings).

**5a — Create the PAT.** As an org owner/member with package rights, create a **classic
PAT** with the **`write:packages`** scope (and `read:packages`). A machine/bot account is
preferable to a personal one. Store it, then set it as a secret on the **source** repo:

```bash
gh secret set PUBLIC_GHCR_PAT --repo agent-harbor/agent-harbor < pat.txt
# Optional: if the PAT owner's login differs from the tag pusher, also set
gh variable set PUBLIC_GHCR_ACTOR --repo agent-harbor/agent-harbor --body "<pat-owner-login>"
```

**5b — Bootstrap the package (one-time).** A package only exists once an image is pushed
to it, and GHCR auto-links the package to its repo from the image's **config label**
`org.opencontainers.image.source` (a _manifest annotation_ does **not** work). Push a first
image carrying that label, authenticated with the PAT (or `gh auth token` if your login
has `write:packages`):

```bash
echo "$PUBLIC_GHCR_PAT" | docker login ghcr.io -u <pat-owner> --password-stdin
printf 'FROM ghcr.io/agent-harbor/agent-harbor:%s-amd64\nLABEL org.opencontainers.image.source=https://github.com/agent-harbor/agent-harbor-public\n' "<version>" \
  | docker build -t ghcr.io/agent-harbor/agent-harbor-public:<version>-amd64 \
                 -t ghcr.io/agent-harbor/agent-harbor-public:latest -f - .
docker push ghcr.io/agent-harbor/agent-harbor-public:<version>-amd64
docker push ghcr.io/agent-harbor/agent-harbor-public:latest
# Verify it linked: gh api orgs/agent-harbor/packages/container/agent-harbor-public --jq .repository.full_name
```

The package is created **private**; leave it private until the public launch and flip it to
**Public** as the final "go public" step (alongside making the `agent-harbor-public` repo
public). After 5a + 5b, every subsequent release's "Push to public GHCR" step works
unattended via the PAT.

## Which workflows use it

All run in the source repo and target `agent-harbor-public`:

| Workflow                                                                      | Action                                                                       |
| ----------------------------------------------------------------------------- | ---------------------------------------------------------------------------- |
| `release.yml`                                                                 | create the public GitHub release (App); push the image to public GHCR (**PAT**, not the App — see Step 5) |
| `sync-ahlib.yml`, `sync-docs.yml`, `sync-rest-client.yml`, `sync-openapi.yml` | push synced content to the mirror                                            |
| `update-public-submodule.yml`                                                 | read the mirror, open a PR bumping the submodule                             |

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
  the "Push to public GHCR" step is (or was) using the **App token**, which can never
  authenticate to GHCR. Make sure that step uses `PUBLIC_GHCR_PAT`, not the App, and that
  the PAT has `write:packages` — see [Step 5](#step-5--the-public-ghcr-push-needs-a-pat-the-app-cant-do-ghcr).
  Linking the package or granting Actions access does **not** help an App token.
- **`denied` with the PAT** — confirm the package exists and is linked to the repo
  (Step 5b), the PAT carries `write:packages`, and (for a fresh org) the package was
  bootstrapped once.
- **Token can't see `agent-harbor-public`** (App API calls) — re-run _Install App_ and add
  that repo.

## References

- [actions/create-github-app-token](https://github.com/actions/create-github-app-token)
- [Authenticating with a GitHub App in Actions](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/making-authenticated-api-requests-with-a-github-app-in-a-github-actions-workflow)
