# GitHub production cutover runbook

This runbook is the operational guide for installing the **Agent Harbor**
GitHub App into a real GitHub organization (github.com or GitHub
Enterprise Server) and verifying the end-to-end webhook → fetch_thread
→ agent → reply path on production infrastructure. It also doubles as
the verification artifact for the GitHub-Channel M3 milestone's
`github_e2e_real_org_canary` entry (a manual, operator-driven test —
there is no corresponding automated test, by design: M1-M3 ship
hermetic mock + wiremock coverage, and the production cutover is the
one path that exercises GitHub's real REST + GraphQL surface).

Audience: Agent Harbor operators / SREs. Assumes familiarity with
the AH server configuration model, the GitHub Apps console
([github.com/settings/apps](https://github.com/settings/apps)), and
the `infra/` repo's secrets layout.

## 1. Prerequisites

An AH server reachable from GitHub at a stable HTTPS URL. Verify:

- The AH server (`ah-rest-server`) is configured with the GitHub
  settings. Each has a `[github]` key in the server's TOML file
  (`--config`), an `AH_GITHUB_*` environment variable and an
  `ah-rest-server` flag; the flag wins over the environment, which
  wins over the file (`specs/Configuration.md`, "`[github]` Section
  (server)"):

  | Setting                                                             | TOML key                   | Environment                                                             | Flag                                |
  | ------------------------------------------------------------------- | -------------------------- | ----------------------------------------------------------------------- | ----------------------------------- |
  | App id (the App's settings page)                                    | `app-id`                   | `AH_GITHUB_APP_ID`                                                      | `--github-app-id`                   |
  | App slug                                                            | `app-slug`                 | `AH_GITHUB_APP_SLUG`                                                    | `--github-app-slug`                 |
  | App private key (PEM file, e.g. `/run/agent-harbor/github-app.pem`) | `app-pem-file`             | `AH_GITHUB_APP_PEM_FILE`                                                | `--github-app-pem-file`             |
  | OAuth client id ("Sign in with GitHub")                             | `oauth-client-id`          | `AH_GITHUB_OAUTH_CLIENT_ID`                                             | `--github-oauth-client-id`          |
  | OAuth client secret                                                 | `oauth-client-secret-file` | `AH_GITHUB_OAUTH_CLIENT_SECRET` or `AH_GITHUB_OAUTH_CLIENT_SECRET_FILE` | `--github-oauth-client-secret-file` |
  | Webhook secret                                                      | `webhook-secret-file`      | `AH_GITHUB_WEBHOOK_SECRET` or `AH_GITHUB_WEBHOOK_SECRET_FILE`           | `--github-webhook-secret-file`      |
  | "Sign in with GitHub" redirect URI                                  | `oauth-redirect-uri`       | `AH_GITHUB_OAUTH_REDIRECT_URI`                                          | `--github-oauth-redirect-uri`       |

  The two secrets are never passed on the command line or written
  into the TOML file: give the server a file holding each (owned by
  the server's user, mode `0600`), or the environment variable
  holding the value. The server verifies every delivery's
  `X-Hub-Signature-256` against the webhook secret before reading
  anything else; without it every GitHub delivery is refused `401`.
  At start the server logs a `GitHub App settings` line saying which
  settings are set (never their values).

- The OAuth redirect URI on the AH server matches the one configured
  in the GitHub app:
  - `${AH_PUBLIC_BASE_URL}/api/v1/chat/github/install-callback` (App
    install)
  - `${AH_PUBLIC_BASE_URL}/api/v1/chat/github/user-oauth-callback`
    (Sign-in-with-GitHub)
- The AH server is reachable from `github.com`'s outbound IPs (see
  [GitHub's "About GitHub's IP addresses"](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/about-githubs-ip-addresses)
  for the current ranges). Test via:
  ```sh
  curl -i https://<ah-instance>/api/v1/chat/github/webhook/test
  # → 401 (unsigned delivery) is OK; non-2xx-non-4xx means egress issue
  ```
- `chat_org_installs`, `chat_user_bindings`, `chat_project_bindings`,
  `chat_webhook_deliveries`, and `start_token_uses` migrations have
  run (sanity-check via `sqlite3` or `psql`).

## 2. GitHub App registration

The production app config lives at the github.com Apps console (or
at `https://<ghes-host>/settings/apps` for GHES).

1. Open <https://github.com/settings/apps/new> (or your org's
   `https://github.com/organizations/<org>/settings/apps/new`).
2. **GitHub App name.** `Agent Harbor` (must be globally unique on
   github.com).
3. **Homepage URL.** `https://agent-harbor.example.com`.
4. **Identifying and authorizing users.** Enable "Sign in with
   GitHub" and set the callback URL to
   `${AH_PUBLIC_BASE_URL}/api/v1/chat/github/user-oauth-callback`.
   Add the `Request user authorization (OAuth) during installation`
   tickbox to a SEPARATE callback URL:
   `${AH_PUBLIC_BASE_URL}/api/v1/chat/github/install-callback`.
5. **Webhook.**
   - Active: yes.
   - Webhook URL: `${AH_PUBLIC_BASE_URL}/api/v1/chat/github/webhook/${WEBHOOK_SECRET}`.
     A GitHub App has ONE webhook URL for every installation, so this
     URL is set once here and never changes per install.
     `${WEBHOOK_SECRET}` is any fixed value chosen now; the server does
     not read it. The gate is `X-Hub-Signature-256` (HMAC-SHA256 over
     the raw body with the App's webhook secret below), verified by the
     AH server before it reads anything else; the install is then
     resolved by the signed payload's `installation.id` (see
     Appendix A).
   - Webhook secret: generate a strong random string (32+ bytes
     base64) and paste it here AND configure it in the AH server's
     webhook secret setting (§1, `github.webhook-secret-file`).
6. **Permissions** (matching the M1 spec's permissions list):
   - **Repository permissions.**
     - Issues: Read & write.
     - Pull requests: Read & write.
     - Discussions: Read & write.
     - Metadata: Read-only.
   - **Organization permissions.**
     - Members: Read-only (for the RBAC `org admin` lookup path).
7. **Subscribe to events:**
   - `issue_comment`
   - `issues`
   - `pull_request`
   - `pull_request_review_comment`
   - `discussion`
   - `discussion_comment`
   - `repository`
   - `installation`
   - `installation_repositories`
8. **Where can this GitHub App be installed?** "Any account" (so any
   AH tenant can install the App into their own org).
9. Click **Create GitHub App**.
10. On the resulting App settings page:
    - Copy the **App ID** (`github.app-id`).
    - Click **Generate a private key** and download the `.pem` file.
      Keep it safe — losing it means re-issuing the App.
    - Copy `Client ID` (`github.oauth-client-id`) and click
      **Generate a new client secret** for the OAuth client secret (§1).

## 3. PEM persistence

Persist the App PEM via the AH infra repo's age-encryption pattern
(mirrors the Telegram bot-token + Slack signing-secret patterns).

```sh
# from the infra repo root
cd secrets/github
age -r $(<../recipients.txt) < agent-harbor.github-app.pem > agent-harbor.github-app.pem.age

# alongside the PEM, store the OAuth + webhook secrets
echo "<oauth_client_id>"     | age -r $(<../recipients.txt) > github_oauth_client_id.age
echo "<oauth_client_secret>" | age -r $(<../recipients.txt) > github_oauth_client_secret.age
echo "<webhook_secret>"      | age -r $(<../recipients.txt) > github_webhook_secret.age
```

The AH server's `secrets-loader` decrypts each of them at boot into
`/run/agent-harbor/` with `0600` permissions, owned by the server's
user, and the deployment points the server's settings at the files
(§1): `AH_GITHUB_APP_PEM_FILE=/run/agent-harbor/github-app.pem`,
`AH_GITHUB_OAUTH_CLIENT_SECRET_FILE` and
`AH_GITHUB_WEBHOOK_SECRET_FILE` at the two secrets, and the
non-secret `AH_GITHUB_APP_ID`, `AH_GITHUB_APP_SLUG` and
`AH_GITHUB_OAUTH_CLIENT_ID` (or the `[github]` section of the
server's TOML file). The deployment's secret plumbing in `infra/`
sets these; a secret file that is missing, empty or readable by
anyone but the server's user stops the server at start with the
setting named. Verify after the redeploy by the server's start-up
log line `GitHub App settings`, whose `app_id`, `app_pem`,
`oauth_client_id`, `oauth_client_secret` and `webhook_secret`
fields must all be `true`.

## 4. First install — canary (manual verification)

This is the `github_e2e_real_org_canary` verification entry.
Execute against a TEST GitHub organization before any tenant-facing
rollout. All eight steps must succeed; any failure surfaces a bug
that blocks the cutover.

1. **Start the install flow.** Open
   `https://<ah-instance>/api/v1/chat/github/install?org_id=<your-tenant>`
   in a browser session that already has an AH user logged in for
   `<your-tenant>`. The session is required and is enforced: the server
   returns 403 when `org_id` is not the tenant the caller is
   authenticated for, because that parameter decides which tenant owns
   the installation the callback creates. On success the AH server
   returns a 303 redirect to
   `https://github.com/apps/<app-slug>/installations/new?state=<opaque>`.
   The `state` value is an opaque handle to a server-side record of the
   authorized tenant; it discloses nothing to GitHub, is single-use, and
   expires after an hour.

2. **Click "Install".** Choose the test organization and grant the
   App access to one or more repositories (any selection works for
   the canary; the dispatcher only acts on bound repos). GitHub
   redirects to
   `${AH_PUBLIC_BASE_URL}/api/v1/chat/github/install-callback?installation_id=<id>&setup_action=install&state=<opaque>`;
   the AH server consumes the install state (refusing any `state` it did
   not issue, or that has expired or already been used), mints an
   installation token, calls `/installation/repositories` to cache the
   allowlist, and writes a row in `chat_org_installs` under the tenant
   recorded at step 1.

3. **Verify the install row.** Inspect:

   ```sql
   SELECT id, channel_type, platform_org_id, tenant_id, installed_at,
          revoked_at, install_metadata
   FROM   chat_org_installs
   WHERE  channel_type = 'github'
   ORDER  BY installed_at DESC
   LIMIT  5;
   ```

   You should see one new row whose `platform_org_id` matches the
   test org's login, `revoked_at IS NULL`, and `install_metadata` is
   a JSON object containing `installation_id`, `account_type`, and
   `repos: [...]` (no per-install webhook or signing secret: deliveries
   are verified with the App's webhook secret and routed by
   `installation_id`).

4. **Sign in via OAuth.** POST to
   `https://<ah-instance>/api/v1/chat/start-tokens` with body:

   ```json
   { "network": "github", "tenant_id": "<your-tenant>" }
   ```

   Capture the returned `authorize_url`, open it in a tab logged
   into the same AH user, complete the OAuth consent, and verify
   the AH callback succeeds.

5. **Verify the user binding row.**

   ```sql
   SELECT id, channel_type, platform_user_id, platform_chat_id,
          ah_user_id, tenant_id, revoked_at, last_seen_at
   FROM   chat_user_bindings
   WHERE  channel_type = 'github'
   ORDER  BY id DESC
   LIMIT  5;
   ```

   One new row should appear, mapping the test user's GitHub user id
   (or login) to the AH user.

6. **Bind a repo + invoke.** In the test org, create an issue on any
   of the installed-app repos. Mint a project-bind token via the AH
   webUI (`Settings → Projects → Generate token for repo X`) and
   post the following as a comment on the issue:

   ```
   @<bot-handle> /connect <token>
   ```

   The bot replies "Repo bound to workspace `<workspace_id>`." within
   ~3 s. Then post:

   ```
   @<bot-handle> what's the test status?
   ```

   The agent (running on the bound workspace) should reply within a
   few seconds. The reply is a new issue comment on the same issue.

7. **Verify the webhook-delivery + project-binding rows.**

   ```sql
   SELECT delivery_id, channel_type, install_id, received_at, event_type
   FROM   chat_webhook_deliveries
   WHERE  channel_type = 'github'
   ORDER  BY received_at DESC
   LIMIT  10;

   SELECT id, channel_type, platform_project_id, platform_project_path,
          tenant_id, workspace_id, bound_at, revoked_at
   FROM   chat_project_bindings
   WHERE  channel_type = 'github'
   ORDER  BY id DESC
   LIMIT  5;
   ```

   Multiple delivery rows for the inbound webhooks, and one active
   project binding for the test repo.

8. **Revoke and verify cleanup.** Open the test org's settings →
   Installed GitHub Apps → Agent Harbor → click "Uninstall". GitHub
   delivers an `installation.deleted` event to the webhook. Verify
   the install row's `revoked_at` is set and any project bindings
   for the repo are revoked too:

   ```sql
   SELECT id, platform_org_id, revoked_at FROM chat_org_installs
   WHERE platform_org_id = '<test-org-login>';

   SELECT id, platform_project_id, revoked_at FROM chat_project_bindings
   WHERE channel_type = 'github';
   ```

   `revoked_at` on the install row MUST be a non-NULL RFC3339
   timestamp within seconds of the uninstall action. Project
   bindings for the repos that were last known accessible to that
   install are also revoked (the M3 `installation.deleted` handler
   walks the install's `repositories` payload and revokes each
   binding by repo id).

If all eight steps succeed, the canary is GREEN and the runbook's
`github_e2e_real_org_canary` verification is satisfied.

## 5. Rollback

If the canary detects a critical issue post-rollout, mitigate
immediately by revoking the install at the DB level:

```sql
UPDATE chat_org_installs
SET    revoked_at = datetime('now')
WHERE  channel_type = 'github'
  AND  platform_org_id = '<test-org-login>'
  AND  revoked_at IS NULL;
```

After updating the row, the next inbound webhook for that install
will return a 404 (the handler resolves only active installs, via
`find_for_github_delivery`). Reverse the rollback by setting
`revoked_at = NULL`.

## 6. GitHub Enterprise Server variant

The same App registration flow runs on a GHES instance with two
differences:

1. **App registration URL.** Use
   `https://<ghes-host>/settings/apps/new` instead of
   `https://github.com/settings/apps/new`. Each GHES instance has
   its own App registry; an App installed on github.com is NOT
   visible on a GHES instance and vice versa.

2. **REST endpoint convention.** GHES exposes the REST API at
   `https://<ghes-host>/api/v3/...` (vs. `https://api.github.com/...`)
   and GraphQL at `https://<ghes-host>/api/graphql` (vs.
   `https://api.github.com/graphql`). The AH adapter automatically
   uses these endpoints when the install row's `platform_base_url`
   column is populated. The install-callback handler sets this
   column to `https://<ghes-host>/api/v3` when the install carries
   a `ghes_host` query parameter.

To install the AH App on a GHES instance, the operator must:

1. Register the App on the GHES instance (step 2 above, with the
   GHES-host-relative URLs).
2. POST the App PEM, App id, OAuth client id, and OAuth client
   secret to the AH server's `infra/` repo under a GHES-specific
   subdirectory (e.g. `secrets/github-ghes-<host>/`).
3. Add a per-GHES entry to the AH config's
   `github_ghes_instances[]` list (one entry per GHES host AH is
   integrated with).
4. Operators run the canary against the GHES install separately
   (this verification is a per-host canary).

For the M3 canary the GHES variant is OPTIONAL — github.com canary
satisfies `github_e2e_real_org_canary`. GHES canaries run when an
operator integrates a specific GHES instance.

## 7. Per-installation concurrency tuning

The AH server enforces a per-installation in-flight cap on outbound
GitHub API calls (default: 10). Tune via the server's TOML file (or
`AH_GITHUB_PER_INSTALL_CONCURRENCY`, or
`--github-per-install-concurrency`):

```toml
[github]
per-install-concurrency = 5
```

Production starts at 10 (the spec's documented default) and reduces
to 5 if the operator observes secondary rate-limit warnings in the
logs (`github: secondary rate limit detected; pausing install`).
Increase to e.g. 20 only after coordinating a quota raise with
GitHub support.

## 8. Secondary rate-limit handling

When GitHub returns a 403 with `X-RateLimit-Remaining: 0` + a
`X-RateLimit-Reset` header, or a 429 with `Retry-After`, the AH
server:

1. Records a pause-until timestamp for the install (the reset time
   plus a 30-second jitter buffer).
2. 200-OKs the offending webhook delivery (GitHub does not retry on
   200; the AH server owns the retry).
3. Queues the delivery in-memory (per-installation `VecDeque`).
4. Subsequent inbound deliveries to the same installation are
   queued, not dispatched, until the pause window expires.
5. A background sweeper task ticks every ~5 s; when the pause
   window expires, the sweeper drains the queue and re-dispatches
   each delivery through the regular path.

Operators monitor for sustained rate-limit pauses via the WARN log
line `github: secondary rate limit detected; pausing install`. The
mitigation is one of:

- Reduce `github_per_install_concurrency` to lower the rate of
  outbound calls.
- Inspect the offending install for anomalous traffic (e.g. a runaway
  PR automation flooding comments). If detected, revoke the install
  with the Section 5 SQL.
- File a quota-raise ticket with GitHub support.

## Appendix A: Webhook URL conventions

A GitHub App has a single App-level webhook URL; GitHub delivers every
installation's events to it (GitHub's REST API exposes only
`GET`/`PATCH /app/hook/config`, with no per-installation URL). The URL
set in §2 step 5 is therefore the only one:

```
${AH_PUBLIC_BASE_URL}/api/v1/chat/github/webhook/${WEBHOOK_SECRET}
```

`${WEBHOOK_SECRET}` is a fixed value chosen at App registration. The
server does not read it, and no value is minted per install (installs
made before 2026-11-18 still carry `webhook_secret` and
`signing_secret` keys in `install_metadata`; nothing reads them). Each
delivery is handled as follows:

1. `X-Hub-Signature-256` (HMAC-SHA256 over the raw body with the App's
   webhook secret, the server's `github.webhook-secret` setting) is verified
   in constant time before anything else is read; a missing or wrong
   signature is answered `401`.
2. The install is the one active `chat_org_installs` row whose
   `install_metadata.installation_id` is the signed payload's
   `installation.id`. No such row, or more than one organization's
   row naming the same installation, answers `404`.

The same flow serves the hosted (multi-tenant PostgreSQL) deployment:
the route is exempt from the tenant middleware, and the install is
resolved through the `chat_install_for_github_installation` SECURITY
DEFINER resolver. The App's webhook URL does not change for it.

Operator steps that stay external: subscribe the App to the
`pull_request` event (§2 step 7) so merges reach the telemetry-badge
confirmation, and, for GitLab, re-register existing hooks to the
per-install URL `/api/v1/chat/gitlab/webhook/{install_id}/{secret}`
(the webhook rescue does it) — see `docs/operations/gitlab-cutover.md`.

## Appendix B: Acceptance criteria summary

The canary (Section 4) is the verification artifact. It is GREEN
when all eight steps succeed against a real test organization.
Re-run the canary whenever any of the following change:

- The GitHub App's permissions / event subscriptions (registration
  edits).
- The webhook signature verification logic.
- The `find_for_github_delivery` / `find_by_installation_id`
  install-resolution chains (and the hosted
  `chat_install_for_github_installation` resolver).
- Any DB migration touching `chat_org_installs`,
  `chat_user_bindings`, `chat_project_bindings`, or
  `chat_webhook_deliveries`.
- The secondary rate-limit handling logic (the M3 pause/queue/resume
  path).
