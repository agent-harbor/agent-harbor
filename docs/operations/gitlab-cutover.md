# GitLab production cutover runbook

This runbook is the operational guide for installing the **Agent Harbor**
GitLab integration into a real GitLab group (gitlab.com or a self-
hosted GitLab instance) and verifying the end-to-end webhook →
`fetch_thread` → agent → reply path on production infrastructure. It
also doubles as the verification artifact for the GitLab-Channel M3
milestone's `gitlab_e2e_real_instance_canary` entry (a manual,
operator-driven test — there is no corresponding automated test, by
design: M1-M3 ship hermetic mock + wiremock coverage, and the
production cutover is the one path that exercises GitLab's real REST

- GraphQL surface).

Audience: Agent Harbor operators / SREs. Assumes familiarity with
the AH server configuration model, the GitLab Applications console
(`https://gitlab.com/-/user_settings/applications`), and the `infra/`
repo's secrets layout.

## 1. Prerequisites

An AH server reachable from GitLab at a stable HTTPS URL. Verify:

- The AH server is configured with the four GitLab settings:
  - `gitlab_oauth_redirect_uri` — absolute URL pointing at
    `${AH_PUBLIC_BASE_URL}/api/v1/chat/gitlab/oauth-callback`.
  - `gitlab_user_oauth_redirect_uri` — absolute URL pointing at
    `${AH_PUBLIC_BASE_URL}/api/v1/chat/gitlab/user-oauth-callback`.
  - For gitlab.com tenants who reuse the AH-owned shared OAuth
    application: `gitlab_oauth_client_id` + `gitlab_oauth_client_secret`
    (loaded from the age-encrypted `infra/secrets/gitlab/...`
    payloads at server start). Self-hosted tenants supply per-instance
    `client_id` + `client_secret` via the install URL.
  - `public_base_url` (general server config) so the GAT-install
    handler can compose the webhook URL when registering group hooks.
- The AH server is reachable from GitLab's outbound IPs. Test via:
  ```sh
  curl -i https://<ah-instance>/api/v1/chat/gitlab/webhook/0/test
  # → 404 (no install 0 with secret "test") is OK; non-2xx-non-4xx means egress issue
  ```
- `chat_org_installs`, `chat_user_bindings`, `chat_project_bindings`,
  `chat_webhook_deliveries`, and `start_token_uses` migrations have
  run (sanity-check via `sqlite3` or `psql`).

## 2. GitLab OAuth application registration (gitlab.com)

The production OAuth application lives at the gitlab.com Applications
console (`https://gitlab.com/-/user_settings/applications`, or
`https://<self-hosted-host>/-/user_settings/applications` for a
self-hosted instance).

1. Open `https://gitlab.com/-/user_settings/applications`.
2. Click **Add new application**.
3. **Name.** `Agent Harbor`.
4. **Redirect URI.** Enter TWO redirect URIs, one per line:
   - `${AH_PUBLIC_BASE_URL}/api/v1/chat/gitlab/oauth-callback`
     (install flow callback).
   - `${AH_PUBLIC_BASE_URL}/api/v1/chat/gitlab/user-oauth-callback`
     (Sign-in-with-GitLab user-binding callback).
5. **Confidential.** Check (yes — AH stores the `client_secret`
   server-side).
6. **Scopes.**
   - `api` — read/write API access (issue notes, MR notes, group
     webhook registration).
   - `read_user` — Sign-in-with-GitLab user record fetch.
   - `read_repository` — `fetch_thread` discussion crawling.
   - `openid`, `profile`, `email` — Sign-in-with-GitLab identity
     proofs.
7. Click **Save application**.
8. On the resulting application page, copy:
   - **Application ID** → `gitlab_oauth_client_id`.
   - **Secret** → `gitlab_oauth_client_secret`.

## 3. Group Access Token creation (gitlab.com Premium+)

The bot's service calls (issue / MR fetches, note posts) use a
**Group Access Token** rather than the OAuth access token. GATs are
long-lived bearer tokens scoped to one group, and they require
Premium+ on gitlab.com (this is what
`gitlab_gat_tier_gating_message` catches automatically — the install
handler rejects Free-tier GATs with a documented Premium+ message and
the PAT workaround). Self-hosted instances do not have this
restriction.

1. Browse to the target group's settings: `https://gitlab.com/<group>/-/settings/access_tokens`.
2. **Token name.** `agent-harbor-bot`.
3. **Expiry.** Up to one year (GitLab caps GAT lifetimes). Calendar
   a renewal task ahead of expiry.
4. **Role.** `Owner` (needed for the group-level webhook registration
   in step 5; lower roles can issue notes but not register group
   hooks).
5. **Scopes.**
   - `api` — full API access (notes + group hooks).
   - `read_api` — read-only fallback if AH ever scales back the
     write surface.
   - `read_repository` — `fetch_thread` discussion crawling.
6. Click **Create group access token**. Copy the resulting token —
   GitLab only shows it once.
7. POST the token to AH via
   `POST /api/v1/chat/gitlab/install/gat`:

   ```sh
   curl -X POST https://<ah-instance>/api/v1/chat/gitlab/install/gat \
     -H "Content-Type: application/json" \
     -H "Authorization: Bearer <ah-api-key>" \
     -d '{"install_id": <id>, "group_access_token": "<gat>"}'
   ```

   The `install_id` is resolved only inside the tenant the credential in
   `Authorization` is authenticated for. Install ids are sequential, so
   they are not a secret and cannot stand in for authorization; an id
   belonging to another tenant returns 404, indistinguishable from one
   that does not exist.

   On a Free-tier group the request returns 400 with the documented
   "Premium+ required" message — see the PAT workaround in Appendix A.
   On Premium+ the response is 200 + `{"stored": true,
"group_webhook_registered": true}`.

## 4. Secret persistence (`infra/` repo)

Persist the OAuth credentials + the GAT via the AH infra repo's
age-encryption pattern (mirrors the GitHub PEM + Slack signing-secret
patterns).

```sh
# from the infra repo root
cd secrets/gitlab
echo "<oauth_client_id>"       | age -r $(<../recipients.txt) > gitlab_oauth_client_id.age
echo "<oauth_client_secret>"   | age -r $(<../recipients.txt) > gitlab_oauth_client_secret.age
# GAT is per-tenant; the AH-internal tenant's GAT belongs in the
# same bundle as the OAuth credentials.
echo "<ah_internal_group_gat>" | age -r $(<../recipients.txt) > gitlab_internal_group_gat.age
```

The AH server's `secrets-loader` decrypts these at boot and points the
matching `ServerConfig` fields at the resulting values. Verify by
inspecting the server's `/api/v1/healthz` response once it's
redeployed with the new secret bundle (the health endpoint includes
a `gitlab_enabled: bool` field — `true` iff the OAuth pair is loaded).

## 5. First install — canary (manual verification)

This is the `gitlab_e2e_real_instance_canary` verification entry.
Execute against a TEST gitlab.com group before any tenant-facing
rollout. All eight steps must succeed; any failure surfaces a bug
that blocks the cutover.

1. **Start the install flow.** From an authenticated AH admin client,
   submit `POST https://<ah-instance>/api/v1/chat/gitlab/install` with
   the following JSON body, then navigate the browser to the URL in the
   response's `Location` header:

   ```json
   {
     "tenant_id": "<your-tenant>",
     "platform_base_url": "https://gitlab.com",
     "group": "<the test group's full path, e.g. acme/platform>",
     "client_id": "<oauth_client_id>",
     "client_secret": "<oauth_client_secret>"
   }
   ```

   `group` names the GitLab group this install serves. The install is
   for that group and no other: AH never infers the group from the
   admin's account.

   The client secret must remain in the request body; never place it in
   the URL. The AH server redirects to
   `https://gitlab.com/oauth/authorize?...&state=<jti>`.

2. **Click "Authorize".** Approve the requested scopes. GitLab
   redirects to
   `${AH_PUBLIC_BASE_URL}/api/v1/chat/gitlab/oauth-callback?code=<code>&state=<jti>`;
   the AH server exchanges the code at `/oauth/token`, fetches the
   admin's user record via `GET /api/v4/user`, resolves the requested
   group via `GET /api/v4/groups/<url-encoded full path>`, and checks
   that the admin is an Owner of it
   (`GET /api/v4/groups/{id}/members/all/{user_id}`, `access_level` 50).
   A group that does not resolve, or an admin below Owner, fails the
   install and writes nothing. Otherwise it mints per-install webhook +
   signing secrets and writes a row in `chat_org_installs` whose
   `platform_org_id` is the group's numeric id (the full path is kept in
   `install_metadata.group_path`). The GAT of step 3 must belong to the
   same group, and every later group call (tier check, hook
   registration, rescue) uses that numeric id.

3. **POST the GAT.** Use the curl from step 7 of section 3 above.
   On gitlab.com Premium+ the response is 200 +
   `group_webhook_registered: true`; the install row's
   `install_metadata.webhook_scope` reads `"group"` and
   `install_metadata.group_webhook_id` is populated.

4. **Verify the install row.** Inspect:

   ```sql
   SELECT id, channel_type, platform_org_id, platform_base_url,
          tenant_id, installed_at, revoked_at,
          json_extract(install_metadata, '$.webhook_scope') AS webhook_scope,
          json_extract(install_metadata, '$.group_webhook_id') AS group_webhook_id
   FROM   chat_org_installs
   WHERE  channel_type = 'gitlab'
   ORDER  BY installed_at DESC
   LIMIT  5;
   ```

   You should see one new row whose `platform_org_id` is the test
   group's numeric id, `platform_base_url = 'https://gitlab.com'`,
   `revoked_at IS NULL`, `webhook_scope = 'group'`, and
   `group_webhook_id` is a positive integer.

5. **Sign in via OAuth.** POST to
   `https://<ah-instance>/api/v1/chat/start-tokens` with body:

   ```json
   { "network": "gitlab", "tenant_id": "<your-tenant>" }
   ```

   Capture the returned `authorize_url`, open it in a tab logged
   into the same AH user, complete the OAuth consent, and verify
   the AH callback succeeds. Verify the row:

   ```sql
   SELECT id, channel_type, platform_user_id, platform_chat_id,
          ah_user_id, tenant_id, revoked_at, last_seen_at
   FROM   chat_user_bindings
   WHERE  channel_type = 'gitlab'
   ORDER  BY id DESC
   LIMIT  5;
   ```

6. **Bind a project + invoke.** In the test group, create an issue
   on any project. Mint a project-bind token via the AH webUI
   (`Settings → Projects → Generate token for project X`). On an
   install whose `webhook_scope` is `"project"`, minting the token first
   registers that project's hook (`POST /api/v4/projects/{id}/hooks`
   with the install's credential), after checking that the credential
   can administer the project, and the token is shown only once the hook
   exists: the comment below is delivered through it. Post the
   following as a comment on the issue:

   ```
   /connect <token>
   ```

   The bot replies "Project bound to workspace `<workspace_id>`."
   within ~3 s. Then post:

   ```
   @<bot-handle> what's the test status?
   ```

   The agent (running on the bound workspace) should reply within a
   few seconds. The reply is a new note on the same issue (or a
   threaded reply if the inbound was inside an existing discussion).

7. **Verify the webhook-delivery + project-binding rows.**

   ```sql
   SELECT delivery_id, channel_type, install_id, received_at, event_type
   FROM   chat_webhook_deliveries
   WHERE  channel_type = 'gitlab'
   ORDER  BY received_at DESC
   LIMIT  10;

   SELECT id, channel_type, platform_project_id, platform_project_path,
          tenant_id, workspace_id, bound_at, revoked_at
   FROM   chat_project_bindings
   WHERE  channel_type = 'gitlab'
   ORDER  BY id DESC
   LIMIT  5;
   ```

   Multiple delivery rows for the inbound webhooks (note + connect
   - follow-up), and one active project binding for the test project.

8. **Revoke and verify cleanup.** Revoke the OAuth grant on the
   GitLab side (`https://gitlab.com/-/user_settings/applications` →
   the AH application → "Revoke"). Then revoke the install in AH:

   ```bash
   curl -X DELETE https://<ah-instance>/api/v1/chat/gitlab/install/<install-id> \
     -H 'Authorization: Bearer <ah-api-key>'
   ```

   After the revoke the next inbound webhook for that install
   returns a 404 (§7).

If all eight steps succeed, the canary is GREEN and the runbook's
`gitlab_e2e_real_instance_canary` verification is satisfied.

## 6. Self-hosted variant

The same flow runs on a self-hosted GitLab instance with three
differences:

1. **Per-instance OAuth application.** Each self-hosted instance has
   its own application registry. The tenant admin opens
   `https://<host>/-/user_settings/applications`, registers an
   application following section 2 above, and supplies the resulting
   `client_id` + `client_secret` via the install URL (step 1 of
   section 5) — these are NOT the AH-owned shared values.

2. **No tier check.** The
   `gitlab_gat_tier_gating_message`-driven Free-tier rejection only
   fires when `install.platform_base_url == "https://gitlab.com"`.
   Self-hosted installs proceed through GAT validation regardless of
   the `plan` field (which most self-hosted instances do not expose
   anyway).

3. **Group webhook scope.** Self-hosted Premium installs work
   identically; self-hosted Free installs fall back to per-project
   webhooks (the install row records `webhook_scope = "project"`, and
   minting a project-bind token registers a hook on
   `/projects/{id}/hooks` before the token is shown; section 5 step 6).

To install on a self-hosted instance, the tenant admin:

1. Registers a per-instance OAuth application (section 2 with the
   instance-relative URLs).
2. Submits `POST https://<ah-instance>/api/v1/chat/gitlab/install`
   from the authenticated admin client with `tenant_id`,
   `platform_base_url`, `client_id`, and `client_secret` in the JSON
   body, then navigates to the returned `Location` URL.
3. Completes the OAuth flow.
4. POSTs a GAT (or PAT — see Appendix A) via `POST /chat/gitlab/install/gat`.
5. Re-runs the canary (section 5 steps 4-8) against the self-hosted
   install.

The AH server requires no per-instance config — `platform_base_url`
is captured per install row and the adapter routes every outbound
call through the right base.

## 7. Rollback

If the canary detects a critical issue post-rollout, mitigate
immediately by revoking the install at the DB level:

```bash
curl -X DELETE https://<ah-instance>/api/v1/chat/gitlab/install/<install-id> \
  -H 'Authorization: Bearer <ah-api-key>'
```

The install is addressed by its `chat_org_installs` id, and the
credential must be the owning tenant's, so the revoke reaches exactly
one install: a group name is not unique across tenants or GitLab
hosts. After the revoke the next inbound webhook for that install
returns a 404 (the dispatcher resolves only active installs), and the
install sends nothing more (`specs/External-Conversation-Routing.md`
§ Edge cases). Reinstate by installing again (§5).

## 8. Webhook auto-disable rescue

GitLab permanently disables a webhook after 40 consecutive delivery
failures (temporary disable kicks in at 4). The AH server counts the
deliveries it receives and fails to dispatch
(`record_webhook_delivery_result`) and surfaces:

- `install_metadata.last_error = "webhook degraded"` at 3 consecutive
  failures (heads-up — operator should investigate before GitLab's
  own auto-disable triggers).
- `install_metadata.last_error = "webhook permanent_disable_soon"` at
  30 consecutive failures (~10 more failures until GitLab disables
  the hook).

A delivery that never reaches AH (a network outage, AH down, a TLS
certificate GitLab refuses) is counted by GitLab only, so these
states stay clear while GitLab disables the hook. Watch GitLab's own
record of the hook too: the group's (or project's) `Settings →
Webhooks` console shows a disabled hook as a yellow/red state, and an
external monitor can poll the same hook through GitLab's API, which
keeps working while AH is down.

When the operator confirms GitLab disabled the webhook, the rescue
procedure is:

1. Diagnose + fix the underlying issue (network outage, AH downtime,
   misconfigured TLS cert, etc.).
2. POST to the rescue endpoint:

   ```sh
   curl -X POST https://<ah-instance>/api/v1/chat/gitlab/webhook-rescue/<install_id> \
     -H "Authorization: Bearer <ah-api-key>"
   ```

   The endpoint is operator-invoked, not GitLab-invoked, so it carries
   the operator's credential and resolves `<install_id>` only within that
   operator's tenant. Another tenant's id returns 404.

   The handler:
   - DELETEs the existing group hook (404 from GitLab is tolerated —
     the hook may already have been removed on the GitLab side).
   - Mints a fresh signing secret + webhook secret.
   - POSTs a new group hook against
     `/api/v4/groups/{id}/hooks` carrying the new signing secret.
   - Updates `install_metadata.webhook_secret`,
     `install_metadata.signing_secret`, and
     `install_metadata.group_webhook_id` atomically.
   - Clears the auto-disable counters (`consecutive_failures = 0`,
     `degraded_at` / `permanent_disable_warning_at` removed).

3. Verify the next inbound delivery succeeds:

   ```sql
   SELECT received_at, event_type FROM chat_webhook_deliveries
   WHERE  channel_type = 'gitlab' AND install_id = <install_id>
   ORDER  BY received_at DESC LIMIT 5;
   ```

For installs whose `webhook_scope = "project"` (Free tier + per-
project hook fallback), the same endpoint repairs every project hook
the install registered: for each bound project it deletes the old hook
(tolerating 404), registers a new one on `/api/v4/projects/{id}/hooks`
with the fresh secrets, and records the new hook id on the project
binding, all in one update. No chat command is needed, since none can
arrive while the hooks are disabled.

## 9. OAuth refresh-token rotation + needs_reauth

GitLab OAuth access tokens live ~2 h; refresh tokens are rotated on
every refresh (a single-use chain). The AH server's
`refresh_oauth_token_with_persistence` helper serializes refresh per
install across every server replica, not only within one process,
because hosted replicas share the install row:

- It refreshes inside a database transaction that holds the install
  row's lock (`SELECT ... FOR UPDATE` on PostgreSQL; the single writer
  on SQLite) and re-reads the tokens under it. When the stored refresh
  token is no longer the one the caller saw, another replica has
  already rotated it, and the caller uses the stored access token
  without calling the provider.
- It writes the rotated pair only where the stored refresh token is
  still the one it spent (compare-and-swap), in the same transaction.
- When the provider answered but the write fails, the spent refresh
  token cannot be used again: the install is marked `needs_reauth` as
  below.

The same rule holds for Linear (`linear-cutover.md` §8). On a 401
from `/oauth/token` the helper:

1. Translates the response to `GitLabError::NeedsReauth`.
2. Sets `install_metadata.needs_reauth = true` and `last_error =
"oauth_refresh_token rejected"`.
3. The webhook handler queues subsequent inbound deliveries in
   `GitLabReauthQueue` (in-memory per install) instead of dispatching
   them; the webhook returns 200 so GitLab does not retry.
4. The WebUI surfaces a "re-authenticate" CTA on the install row
   (M4 wires this into the dashboard).
5. The admin re-runs the secret-safe `POST /api/v1/chat/gitlab/install`
   flow described in section 5. On
   successful re-auth the install row's `needs_reauth` flag clears
   (the new `oauth_refresh_token` overwrites the stale one); the
   queued deliveries are drained on the next supervisor tick (M4).

For now (M3 ships the queue but not the auto-drain), operators
manually drain the queue post-reauth by replaying the queued
deliveries from the AH server's logs (the queue is in-memory and
clears on server restart).

## Appendix A: PAT workaround for Free-tier gitlab.com tenants

When `gitlab_gat_tier_gating_message` rejects a GAT install with the
documented Premium+ error, the workaround is to use a **Personal
Access Token** from a dedicated bot user account:

1. Create a separate gitlab.com user (e.g. `agent-harbor-bot`) and
   add them as an `Owner` or `Maintainer` of the target group.
2. As that user, browse to
   `https://gitlab.com/-/user_settings/personal_access_tokens`.
3. Create a token with scopes: `api`, `read_api`, `read_repository`.
   Set an expiry of up to one year.
4. POST it to AH via the same `/chat/gitlab/install/gat` endpoint —
   the handler validates the token via `GET /api/v4/user` exactly
   like a GAT, and proceeds without the `/groups/{id}` tier check
   (the install record's `webhook_scope` falls back to `project`
   because PATs cannot register group-level webhooks).
5. Each project's hook is registered when its project-bind token is
   minted (section 5 step 6), so the `/connect` comment arrives over
   it; everything else flows identically to the GAT path.

The PAT is bound to the bot user account, not to the group; rotating
or revoking the bot user disables the integration cleanly.

## Appendix B: Webhook URL conventions

The server registers each install's hook itself, at a URL that names
the install and embeds its routing secret:

```
${AH_PUBLIC_BASE_URL}/api/v1/chat/gitlab/webhook/${INSTALL_ID}/${WEBHOOK_SECRET}
```

`${INSTALL_ID}` is the `chat_org_installs` row id; `${WEBHOOK_SECRET}`
is minted on install and persisted in
`chat_org_installs.install_metadata.webhook_secret`. Both must match an
active GitLab install; GitLab does not validate either. The install id
is what lets the hosted (multi-tenant PostgreSQL) deployment resolve a
delivery before any organization is known (the
`chat_install_for_gitlab_webhook` SECURITY DEFINER resolver).

This is the only GitLab hook URL the server accepts. The former
one-segment
`${AH_PUBLIC_BASE_URL}/api/v1/chat/gitlab/webhook/${WEBHOOK_SECRET}`
is refused with `404` on every deployment, single-database ones
included, so a hook registered before 2026-11-18 delivers nothing.
**Operator step on upgrade:** re-register every existing GitLab hook to
the per-install URL, with the webhook rescue (`POST
/api/v1/chat/gitlab/webhook-rescue/<install_id>`, Section 8) or by
storing the Group Access Token again.

Every delivery is authenticated BEFORE the dispatcher runs, by the
scheme recorded in `install_metadata.signature_scheme` when the server
registered the hook, and by that scheme only:

- **`signed`** (GitLab 19.1 and later): the server registers the hook
  with a signing token (`whsec_<base64 key>`, kept as the install's
  `signing_secret`). GitLab's `webhook-signature` header carries one or
  more space-separated `v1,<base64 signature>` values, each an
  HMAC-SHA256, under the base64-decoded key, of
  `<webhook-id>.<webhook-timestamp>.<raw body>` from the `webhook-id`
  and `webhook-timestamp` headers. A delivery is accepted when any
  listed signature matches (compared in constant time) and the
  timestamp is within five minutes of the server's clock.
- **`legacy`** (an instance without signing tokens): the hook is
  registered with a secret token, and the `X-Gitlab-Token` header must
  equal it (constant-time comparison).

A delivery that does not satisfy its install's scheme is refused, and
an install's scheme never falls back to the other.

## Appendix C: Acceptance criteria summary

The canary (Section 5) is the verification artifact. It is GREEN
when all eight steps succeed against a real test group on gitlab.com.
Re-run the canary whenever any of the following change:

- The GitLab OAuth application's redirect URIs / scopes (re-register).
- The webhook signature verification logic.
- The `find_for_gitlab_webhook` install-resolution chain (and the
  hosted `chat_install_for_gitlab_webhook` resolver).
- Any DB migration touching `chat_org_installs`,
  `chat_user_bindings`, `chat_project_bindings`, or
  `chat_webhook_deliveries`.
- The OAuth refresh-token rotation logic
  (`refresh_oauth_token_with_persistence`).
- The auto-disable monitoring / rescue endpoint.
