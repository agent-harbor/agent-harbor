# Linear production cutover runbook

This runbook is the operational guide for installing the **Agent Harbor**
Linear integration into a real Linear workspace and verifying the
end-to-end `AppUserNotification → acknowledge_invocation → fetch_thread
→ agent → commentCreate` path on production infrastructure. It also
doubles as the verification artifact for the Linear-Channel M3
milestone's `linear_e2e_real_workspace_canary` entry (a manual,
operator-driven test — there is no corresponding automated test, by
design: M1-M3 ship hermetic mock + wiremock coverage, and the
production cutover is the one path that exercises Linear's real
GraphQL surface).

Audience: Agent Harbor operators / SREs. Assumes familiarity with the
AH server configuration model, the Linear Developer console
(`https://linear.app/<workspace>/settings/api`), and the `infra/`
repo's secrets layout (age-encryption pattern; mirrors the GitHub +
GitLab + Slack runbooks).

## 1. Prerequisites

An AH server reachable from Linear at a stable HTTPS URL. Verify:

- The AH server is configured with the four Linear settings:
  - `linear_oauth_client_id` + `linear_oauth_client_secret` (loaded
    from the age-encrypted `infra/secrets/linear/...` payloads at
    server start; Linear is **SaaS-only** so there is one shared
    AH-owned OAuth app — no per-tenant base URL).
  - `linear_oauth_redirect_uri` — absolute URL pointing at
    `${AH_PUBLIC_BASE_URL}/api/v1/chat/linear/oauth-callback`
    (install flow callback).
  - `linear_user_oauth_redirect_uri` — absolute URL pointing at
    `${AH_PUBLIC_BASE_URL}/api/v1/chat/linear/user-oauth-callback`
    (Sign-in-with-Linear user-binding callback).
  - `public_base_url` (general server config) so the install handler
    can compose the webhook URL when subscribing to
    `AppUserNotification` events.
- The AH server is reachable from Linear's outbound IPs. Test via:
  ```sh
  curl -i https://<ah-instance>/api/v1/chat/linear/webhook/test
  # → 404 (no install with secret "test") is OK; non-2xx-non-4xx means egress issue
  ```
- `chat_org_installs`, `chat_user_bindings`, `chat_project_bindings`,
  `chat_webhook_deliveries`, and `start_token_uses` migrations have
  run (sanity-check via `sqlite3` or `psql`).

## 2. Linear OAuth application registration

The production OAuth application is registered at
`https://linear.app/<workspace>/settings/api`. AH owns the app under
the `agent-harbor.internal` workspace; tenants do not register their
own.

1. Sign into the `agent-harbor.internal` Linear workspace as an
   admin. Browse to **Settings → API → Applications → Create new
   application**.
2. **Name.** `Agent Harbor`.
3. **Developer URL.** `https://agent-harbor.dev`.
4. **Description.** "Agent Harbor agent for Linear issues — responds
   to @-mentions and assignments as a first-class agent user."
5. **Redirect URIs.** Enter TWO redirect URIs, one per line:
   - `${AH_PUBLIC_BASE_URL}/api/v1/chat/linear/oauth-callback`
     (install flow callback).
   - `${AH_PUBLIC_BASE_URL}/api/v1/chat/linear/user-oauth-callback`
     (Sign-in-with-Linear user-binding callback).
6. **Webhook URL.** Leave blank — the AH install flow registers
   workspace-specific webhooks automatically via the
   `webhookCreate` mutation at install time.
7. **Scopes.** The following are required, ALL of them MUST be
   selected at registration time:
   - `read` — issue + comment + workspace metadata reads.
   - `write` — comment creation, agent-session creation, agent-
     activity creation.
   - `issues:create` — (reserved for future milestones; AH does not
     currently create issues, but the scope is required at install
     time and CANNOT be retro-applied).
   - `comments:create` — `commentCreate` mutation (outbound replies).
   - `app:mentionable` — Linear's agent-app guard; without this, the
     bot does not appear in the @-mention dropdown.
   - `app:assignable` — required so the bot can be assigned to issues.
   - **`actor=app`** — Linear's switch that flips the OAuth grant
     from acting-as-the-installer to acting-as-the-app (Agent
     Harbor's identity). **This scope CANNOT be added to an existing
     install** — Linear's API rejects the install if `actor=app` is
     missing from the initial OAuth scope list.
8. Click **Save application**.
9. On the resulting application page, copy:
   - **Client ID** → `linear_oauth_client_id`.
   - **Client secret** → `linear_oauth_client_secret`.
   - **Signing secret** (the per-app HMAC secret Linear uses to sign
     `AppUserNotification` webhook payloads) → kept for the per-
     install signing-secret fallback only; per-install secrets are
     minted by AH on install and persisted to
     `chat_org_installs.install_metadata.signing_secret`.

The `actor=app` scope is the most failure-prone check. Verify the
install handler's pre-flight by running:

```sh
curl -s https://<ah-instance>/api/v1/chat/linear/install?tenant_id=test&scope_test=read,write
# → 400 with body "scope_test: missing required scope actor=app"
```

(Returning 400 + the documented `actor=app` message is the contract
the `linear_oauth_install_without_actor_app_rejected` M2 test
exercises.)

## 3. Secret persistence (`infra/` repo)

Persist the OAuth credentials via the AH infra repo's age-encryption
pattern (mirrors the GitHub PEM, GitLab OAuth, and Slack
signing-secret patterns).

```sh
# from the infra repo root
cd secrets/linear
echo "<oauth_client_id>"     | age -r $(<../recipients.txt) > linear_oauth_client_id.age
echo "<oauth_client_secret>" | age -r $(<../recipients.txt) > linear_oauth_client_secret.age
```

The AH server's `secrets-loader` decrypts these at boot and points the
matching `ServerConfig` fields at the resulting values. Verify by
inspecting the server's `/api/v1/healthz` response once it's
redeployed with the new secret bundle (the health endpoint includes
a `linear_enabled: bool` field — `true` iff the OAuth pair is loaded).

## 4. First install — canary (manual verification)

This is the `linear_e2e_real_workspace_canary` verification entry.
Execute against the AH-internal Linear workspace before any
tenant-facing rollout. All eight steps must succeed; any failure
surfaces a bug that blocks the cutover.

1. **Start the install flow.** Open
   `https://<ah-instance>/api/v1/chat/linear/install?tenant_id=<ah-internal-tenant>`
   in a browser session that already has an AH user logged in for
   `<ah-internal-tenant>`. The AH server returns a 303 redirect to
   `https://linear.app/oauth/authorize?...&state=<jti>&actor=app`.

2. **Click "Authorize Agent Harbor".** Approve the requested
   scopes — verify that the consent screen lists all seven scopes
   from §2.7 above, including the `actor=app` indicator (Linear's
   UI displays this as "Sign in as Agent Harbor"). Linear redirects
   to `${AH_PUBLIC_BASE_URL}/api/v1/chat/linear/oauth-callback?code=<code>&state=<jti>`;
   the AH server exchanges the code at
   `https://api.linear.app/oauth/token`, confirms the returned
   `scope` list contains `actor=app` (rejects with 400 otherwise),
   fetches the workspace UUID via the `Viewer { organization { id } }`
   query, mints per-install webhook + signing secrets, and writes a
   row in `chat_org_installs`. In the same transaction, the
   install handler calls Linear's `webhookCreate` mutation to
   subscribe to the workspace's `AppUserNotification` events at
   `${AH_PUBLIC_BASE_URL}/api/v1/chat/linear/webhook/${webhook_secret}`.

3. **Verify the install row.** Inspect:

   ```sql
   SELECT id, channel_type, platform_org_id, platform_base_url,
          tenant_id, installed_at, revoked_at,
          json_extract(install_metadata, '$.bot_handle')        AS bot_handle,
          json_extract(install_metadata, '$.linear_webhook_id') AS linear_webhook_id
   FROM   chat_org_installs
   WHERE  channel_type = 'linear'
   ORDER  BY installed_at DESC
   LIMIT  5;
   ```

   You should see one new row whose `platform_org_id` matches the
   workspace UUID, `platform_base_url IS NULL` (Linear is SaaS-only),
   `revoked_at IS NULL`, `bot_handle = 'agent-harbor'`, and
   `linear_webhook_id` is a Linear-issued UUID string (proves the
   automatic webhook subscription from step 2 succeeded).

4. **Sign in via OAuth (Sign-in-with-Linear).** POST to
   `https://<ah-instance>/api/v1/chat/start-tokens` with body:

   ```json
   { "network": "linear", "tenant_id": "<ah-internal-tenant>" }
   ```

   Capture the returned `authorize_url`, open it in a tab logged
   into the same AH user, complete the OAuth consent, and verify
   the AH callback succeeds. Verify the row:

   ```sql
   SELECT id, channel_type, platform_user_id, platform_chat_id,
          ah_user_id, tenant_id, revoked_at, last_seen_at
   FROM   chat_user_bindings
   WHERE  channel_type = 'linear'
   ORDER  BY id DESC
   LIMIT  5;
   ```

5. **Bind a team + invoke.** In the test workspace, create an issue
   in any team. Mint a project-bind token via the AH WebUI
   (`Settings → Projects → Generate token for project X`) and post
   the following as a comment on the issue (Flow A — Linear's
   `/connect <token>` pattern; the bot reads the comment body, the
   token routes to `chat_project_bindings.platform_project_id =
<team.id>`):

   ```
   /connect <token>
   ```

   The bot replies "Team bound to workspace `<workspace_id>`."
   within ~3 s. Then post:

   ```
   @agent-harbor what's the test status?
   ```

   Within 100 ms the bot should post a `thought` activity ("Thinking…")
   — this is the Linear `AgentSessionLifecycle` 10-second SLA, and
   the `acknowledge_invocation` round-trip is the seam that satisfies
   it. The agent's full reply lands ≤30 s later as a new comment
   on the issue (or a threaded reply if the inbound was a sub-
   comment in an existing tree).

6. **Verify the webhook-delivery + project-binding rows.**

   ```sql
   SELECT delivery_id, channel_type, install_id, received_at, event_type
   FROM   chat_webhook_deliveries
   WHERE  channel_type = 'linear'
   ORDER  BY received_at DESC
   LIMIT  10;

   SELECT id, channel_type, platform_project_id, platform_project_path,
          tenant_id, workspace_id, bound_at, revoked_at
   FROM   chat_project_bindings
   WHERE  channel_type = 'linear'
   ORDER  BY id DESC
   LIMIT  5;
   ```

   One delivery row per inbound `AppUserNotification` event, each
   with a distinct `delivery_id` (the event's `Linear-Delivery`
   header, Appendix B), and one active project binding for the test
   team.

7. **Verify thread fetch context.** The bot's response should
   reflect the cycle + project context. In an issue assigned to a
   live cycle, ask:

   ```
   @agent-harbor what cycle is this in?
   ```

   The reply should name the cycle + the days remaining + the parent
   project name + lead. This proves M2's `fetch_thread` metadata
   enrichment is wired end-to-end against the real Linear GraphQL
   surface.

8. **Revoke and verify cleanup.** Revoke the OAuth grant on the
   Linear side (`https://linear.app/<workspace>/settings/api` → the
   AH application → "Revoke"). Manually mark the install as revoked
   in AH (until a future milestone ships the revocation listener):

   ```sql
   UPDATE chat_org_installs
   SET    revoked_at = datetime('now')
   WHERE  channel_type = 'linear'
     AND  platform_org_id = '<workspace_uuid>';
   ```

   After the update the next inbound webhook for that install
   returns a 404 (the dispatcher resolves only active installs via
   `find_by_webhook_secret`). Reverse by setting `revoked_at = NULL`.

If all eight steps succeed, the canary is GREEN and the runbook's
`linear_e2e_real_workspace_canary` verification is satisfied.

## 5. Webhook subscription verification

The install flow automatically subscribes to `AppUserNotification`
events via the `webhookCreate` GraphQL mutation:

```graphql
mutation {
  webhookCreate(
    input: {
      url: "https://<ah-instance>/api/v1/chat/linear/webhook/<secret>"
      resourceTypes: ["AppUserNotification"]
      teamIds: [] # subscribe at workspace scope
    }
  ) {
    success
    webhook {
      id
    }
  }
}
```

To verify the subscription is healthy post-install, query the
workspace's webhook list:

```graphql
query {
  webhooks {
    nodes {
      id
      url
      resourceTypes
      enabled
    }
  }
}
```

Run this via Linear's GraphiQL console at
`https://studio.apollographql.com/sandbox/explorer` with the
workspace's API key. The list should contain exactly one webhook
whose `url` ends in the install row's `webhook_secret` and whose
`resourceTypes` contains `"AppUserNotification"`. If the row is
missing, run:

```sh
curl -X POST https://<ah-instance>/api/v1/chat/linear/webhook-resubscribe/<install_id>
```

(The resubscribe endpoint is reserved for a follow-up milestone — for
M3, manually `webhookCreate` via GraphiQL is the workaround.)

## 6. Rollback

If the canary detects a critical issue post-rollout, mitigate
immediately by revoking the install at the DB level:

```sql
UPDATE chat_org_installs
SET    revoked_at = datetime('now')
WHERE  channel_type = 'linear'
  AND  platform_org_id = '<workspace_uuid>'
  AND  revoked_at IS NULL;
```

After updating the row, the next inbound webhook for that install
will return a 404 (the dispatcher resolves only active installs via
`find_by_webhook_secret`). Reverse the rollback by setting
`revoked_at = NULL`.

## 7. Complexity-budget monitoring

Linear publishes a per-app rate limit of:

- **5 000 GraphQL requests per rolling hour**, AND
- **2 000 000 complexity points per rolling hour**

per OAuth access token. AH's adapter records the cumulative
complexity points from every GraphQL response's
`X-RateLimit-Complexity-Used` header into the per-install rolling-
hour window managed by `LinearComplexityTracker`. Two thresholds
matter for operators:

- **80 % budget consumed → "rate-limit pressure" alert.** The
  supervisor flips `install_metadata.last_error = "rate-limit pressure"`
  on the install row. Surface this in the operator dashboard;
  investigate which workflow is generating the load (e.g. a flurry of
  `fetch_thread` calls against very-large issue trees).
- **95 % budget consumed → throttle.** The webhook handler queues
  fresh inbound deliveries in-memory (`LinearThrottleQueue`) and
  200-acks them so Linear suppresses retries. A background sweeper
  drains the queue once the rolling window resets (typically within
  the next hour — `LinearComplexityTracker::is_throttled` flips back
  to `false` at the boundary).

The alert clears automatically when the window drops below 60 % of
budget (the hysteresis between 60 % clear / 80 % raise avoids
alert-flapping at boundary loads). No operator action is required to
clear the alert.

To diagnose persistent 80 %+ usage:

1. Query the install's recent webhook-delivery volume:
   ```sql
   SELECT DATE(received_at) AS day, COUNT(*) AS deliveries
   FROM   chat_webhook_deliveries
   WHERE  channel_type = 'linear' AND install_id = <install_id>
   GROUP  BY DATE(received_at)
   ORDER  BY day DESC LIMIT 7;
   ```
2. Cross-reference against `chat_project_bindings` row count — a
   high-binding install drives one `fetch_thread` per inbound
   webhook, which is the dominant complexity-cost call.
3. If the workload is steady-state, reach out to Linear support for
   a per-app quota raise (Linear's published quotas are negotiable
   for high-volume production integrations).

## 8. OAuth token refresh + needs_reauth

Linear's OAuth access tokens are long-lived (typically multi-week)
but should be refreshed proactively before any documented expiry.
The AH server's `refresh_oauth_token_with_persistence` helper (in
`crates/ah-rest-server/src/linear_inbound.rs`) coalesces concurrent
refresh attempts via a per-install Mutex (mirrors the GitLab M3
refresh pattern) so two parallel webhook dispatches don't both
consume any single-use refresh token. On a 401 from
`/oauth/token` the helper:

1. Surfaces `LinearError::Api { message: ... }`.
2. The caller (the inbound dispatcher's refresh-on-401 path) flips
   `install_metadata.needs_reauth = true` and queues subsequent
   inbound deliveries in `LinearThrottleQueue` until re-auth
   succeeds.
3. The WebUI surfaces a "re-authenticate" CTA on the install row
   (planned for a follow-up milestone — for now operators detect
   `needs_reauth = true` via the SQL query below).

```sql
SELECT id, platform_org_id, tenant_id,
       json_extract(install_metadata, '$.needs_reauth') AS needs_reauth,
       json_extract(install_metadata, '$.last_error')   AS last_error
FROM   chat_org_installs
WHERE  channel_type = 'linear'
  AND  json_extract(install_metadata, '$.needs_reauth') = 1;
```

Recover by re-running the install flow at
`https://<ah-instance>/api/v1/chat/linear/install?tenant_id=<their-tenant>`.
On successful re-auth the install row's `needs_reauth` flag clears
(the new `oauth_refresh_token` overwrites the stale one); the queued
deliveries are drained on the next sweeper tick.

## Appendix A: Webhook URL conventions

The webhook URL embeds a per-install secret:

```
${AH_PUBLIC_BASE_URL}/api/v1/chat/linear/webhook/${WEBHOOK_SECRET}
```

The `${WEBHOOK_SECRET}` portion is minted on install and persisted in
`chat_org_installs.install_metadata.webhook_secret`. This is OUR
routing token — Linear does not validate it. The canonical signature
gate is the `Linear-Signature` header (HMAC-SHA256 over the raw body
with the install's `signing_secret`), enforced by the AH server
BEFORE the dispatcher runs. In addition, AH applies an IP-allowlist
defense-in-depth via `signature::verify_source_ip` (Linear publishes a
documented CIDR range; the IP check has a test-mode bypass for
hermetic tests).

## Appendix B: Idempotency

Linear identifies each payload by its `Linear-Delivery` header
(`specs/External-Conversation-Routing.md`, per-network feature
matrix). The body's `webhookId` names the webhook subscription and is
the same for every event it sends, so it is not a delivery key. The
AH webhook handler reads `Linear-Delivery` and dedups via the standard
`chat_webhook_deliveries.delivery_id` table. A retry of an
already-processed delivery 200-acks immediately and does NOT
re-invoke the dispatcher; two distinct events from one subscription
are each dispatched. The `linear_webhook_retry_idempotent`
verification covers both cases end-to-end.

## Appendix C: Acceptance criteria summary

The canary (Section 4) is the verification artifact. It is GREEN
when all eight steps succeed against a real test workspace. Re-run
the canary whenever any of the following change:

- The Linear OAuth application's redirect URIs / scopes (re-register
  the application from scratch — `actor=app` is the load-bearing
  scope that CANNOT be added incrementally).
- The webhook signature verification logic.
- The `find_by_webhook_secret` install-resolution chain.
- Any DB migration touching `chat_org_installs`,
  `chat_user_bindings`, `chat_project_bindings`, or
  `chat_webhook_deliveries`.
- The OAuth refresh-token rotation logic
  (`refresh_oauth_token_with_persistence`).
- The complexity-budget tracker / throttle queue (the M3 supervisor
  changes).
