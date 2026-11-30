# Slack production cutover runbook

This runbook is the operational guide for installing the **Agent Harbor**
Slack app into a real Slack workspace and verifying the end-to-end
chat → agent → reply path on production infrastructure. It also
doubles as the verification artifact for the Slack-Chat milestone's
`slack_e2e_real_workspace_canary` entry (a manual, operator-driven
test — there is no corresponding automated test, by design: M1-M3
ship hermetic mock + wiremock coverage, and the production cutover
is the one path that exercises Slack's real API surface).

Audience: Agent Harbor operators / SREs. Assumes familiarity with
the AH server configuration model, the Slack Apps console
([api.slack.com/apps](https://api.slack.com/apps)), and the `infra/`
repo's secrets layout.

## 1. Prerequisites

An AH server reachable from Slack at a stable HTTPS URL. Verify:

- The AH server is configured with the three Slack settings:
  - `slack_client_id` — from the Slack Apps console "Basic Information" page after the app is registered.
  - `slack_client_secret` — same source.
  - `slack_signing_secret` — same source (the value you use to verify `X-Slack-Signature` on every inbound).
- The OAuth redirect URI on the AH server matches the one configured in the Slack app:
  - `${AH_PUBLIC_BASE_URL}/api/v1/chat/slack/oauth-callback` (workspace install)
  - `${AH_PUBLIC_BASE_URL}/api/v1/chat/slack/user-oauth-callback` (Sign-in-with-Slack)
- The AH server is reachable from `slack.com`'s outbound IPs. Test via:
  ```sh
  curl -i https://<ah-instance>/api/v1/chat/slack/webhook/test
  # → 404 (no install with secret "test") is OK; non-2xx-non-4xx means egress issue
  ```
- `chat_org_installs`, `chat_user_bindings`, `chat_room_bindings`, and
  `start_token_uses` migrations have run (sanity-check via `sqlite3`
  or `psql`).

## 2. Slack app registration

The production app manifest lives at
`infra/slack/agent-harbor.manifest.json` in this repo. It declares
OAuth scopes, event subscriptions, slash commands, and the interactive
component URL.

1. Open <https://api.slack.com/apps?new_app=1> and choose **"From an app manifest"**.
2. Select the Slack workspace where the app's _developer org_ lives
   (for AH this is the Agent Harbor internal workspace).
3. Paste the contents of `infra/slack/agent-harbor.manifest.json`.
   Before pasting, substitute the placeholders:
   - `${AH_PUBLIC_BASE_URL}` → the public base URL of the AH server (e.g. `https://app.agent-harbor.example.com`).
     The Events API and Interactivity request URLs are app-level: Slack
     sends every workspace's events to the one URL the app configures,
     and confirms it with a `url_verification` challenge before the
     settings can be saved, before any workspace has installed the app
     (Appendix A).
4. Review the OAuth scopes against the manifest: 16 bot scopes, plus the 3
   Sign-in-with-Slack user scopes (`openid`, `email`, `profile`). The app
   declares both sets, but Slack refuses a flow that requests them together
   (`invalid_scope`), so they are always requested in separate flows: the
   install asks for the bot scopes only, and the sign-in of §4 step 4 asks
   for the three user scopes only.
5. Click **Create**.
6. From the **Basic Information** page, copy `client_id`,
   `client_secret`, and `signing_secret`.

## 3. Secret persistence

The three credentials above are sensitive; persist them in the AH
infra repo's secrets directory using the same age-encryption pattern
as Telegram bot tokens.

```sh
# from the infra repo root
cd secrets/slack
echo "<client_id>"        | age -r $(<../recipients.txt) > slack_client_id.age
echo "<client_secret>"    | age -r $(<../recipients.txt) > slack_client_secret.age
echo "<signing_secret>"   | age -r $(<../recipients.txt) > slack_signing_secret.age
```

The AH server reads these via the standard `secrets-loader` cycle on
startup; verify by inspecting the server's `/api/v1/healthz` response
once it's redeployed with the new secret bundle (the health endpoint
includes a `slack_enabled: bool` field — `true` iff all three values
are loaded).

## 4. First install — canary (manual verification)

This is the `slack_e2e_real_workspace_canary` verification entry.
Execute against a TEST Slack workspace before any tenant-facing
rollout. All ten steps must succeed; any failure surfaces a bug
that blocks the cutover.

1. **Start the install flow.** Open
   `https://<ah-instance>/api/v1/chat/slack/install?org_id=<your-tenant>`
   in a browser session that already has an AH user logged in for
   `<your-tenant>`. The session is required and is enforced: the server
   returns 403 when `org_id` is not the tenant the caller is
   authenticated for, because that parameter decides which tenant's data
   key encrypts the bot token the callback stores. The `state` in the
   resulting redirect is an opaque handle to a server-side record of the
   authorized tenant; it discloses nothing to Slack, is single-use, and
   expires after an hour. The callback refuses any `state` this server
   did not issue.

2. **Authorize on a test workspace.** Slack redirects to the OAuth
   consent screen showing the 16 bot scopes and no user scopes. Click
   **Allow**. Slack redirects to
   `${AH_PUBLIC_BASE_URL}/api/v1/chat/slack/oauth-callback?code=...&state=...`;
   the AH server exchanges the code for an `xoxb-...` token via
   `oauth.v2.access` and returns a "Slack workspace connected" HTML
   response.

3. **Verify the install row.** Inspect:

   ```sql
   SELECT id, channel_type, platform_org_id, tenant_id, installed_at,
          revoked_at, enterprise_id, install_metadata
   FROM   chat_org_installs
   WHERE  channel_type = 'slack'
   ORDER  BY installed_at DESC
   LIMIT  5;
   ```

   You should see one new row whose `platform_org_id` matches the
   test workspace's `team_id`, `revoked_at IS NULL`, and
   `install_metadata` is a JSON object containing `webhook_secret`,
   `signing_secret`, `bot_user_id`, and `scopes`. For an Enterprise
   Grid install, `enterprise_id` will be populated.

4. **Sign in via OIDC.** POST to `https://<ah-instance>/api/v1/chat/start-tokens`
   with body:

   ```json
   { "network": "slack", "tenant_id": "<your-tenant>" }
   ```

   Capture the returned `authorize_url`, open it in a tab logged into
   the same AH user, complete the OIDC consent, and verify the AH
   callback succeeds.

5. **Verify the user binding row.**

   ```sql
   SELECT id, channel_type, platform_user_id, platform_chat_id,
          ah_user_id, tenant_id, revoked_at, last_seen_at
   FROM   chat_user_bindings
   WHERE  channel_type = 'slack'
   ORDER  BY id DESC
   LIMIT  5;
   ```

   One new row should appear, mapping the test user's Slack `U…` id to
   the AH user.

6. **DM the bot.** Open the bot's profile in Slack, choose
   **Message**, and send `hello`. Within 5 s you should see the bot
   reply (the M3 DM path runs through `ProductionSlackDispatcher`).
   If the bot does NOT reply, check:
   - The webhook URL is reachable (curl test, step 1).
   - `signing_secret` matches the value in `install_metadata` (signature
     verification logs `401`).
   - The dispatcher is wired (the supervisor config carries a
     `slack_dispatcher`).

7. **Bind a channel.** Mint a room-bind token via the AH webUI
   (`Settings → Chat rooms → Generate token`). Invite the bot to the
   test channel: `/invite @AgentHarbor`. Then run:

   ```
   /connect <token>
   ```

   The bot replies "Connected to workspace `<workspace_id>`." within
   ~2 s.

8. **Verify the room binding row.**

   ```sql
   SELECT id, channel_type, platform_chat_id, tenant_id, workspace_id,
          bound_by_ah_user_id, bound_at, revoked_at
   FROM   chat_room_bindings
   WHERE  channel_type = 'slack'
   ORDER  BY id DESC
   LIMIT  5;
   ```

   One new row for the bound channel.

9. **Ask the agent.** In the bound channel, run:

   ```
   /ask what's the AH server version?
   ```

   The agent (running on the bound workspace) should reply within a
   few seconds. The reply is posted via `chat.postMessage` to the
   same channel.

10. **Revoke and verify cleanup.** Open the test workspace's app-
    management UI (Workspace settings → Configure apps → Agent Harbor
    → Remove app). Slack delivers a `tokens_revoked` event to the
    webhook. Verify the install row's `revoked_at` is set:
    ```sql
    SELECT id, platform_org_id, revoked_at FROM chat_org_installs
    WHERE platform_org_id = '<test-team-id>';
    ```
    `revoked_at` MUST be a non-NULL RFC3339 timestamp within seconds
    of the revoke action.

If all ten steps succeed, the canary is GREEN and the runbook's
`slack_e2e_real_workspace_canary` verification is satisfied.

## 5. Rollback

If the canary detects a critical issue post-rollout, mitigate
immediately by revoking the install at the DB level:

```sql
UPDATE chat_org_installs
SET    revoked_at = datetime('now')
WHERE  channel_type  = 'slack'
  AND  platform_org_id = '<team-or-enterprise-id>'
  AND  revoked_at IS NULL;
```

After updating the row, the next inbound event for that install will
return a 404 (the dispatcher resolves only active installs via
`find_by_event`). Reverse the rollback by setting `revoked_at = NULL`.

## 6. Marketplace prep (deferred)

Once the per-tenant canary is GREEN and the app has been running in
production for ≥30 days without incident, prepare for the Slack
Marketplace listing. Marketplace listing tightens Slack's rate-
limits (e.g. `conversations.history` moves from 1/min to ~50/min),
which is the primary reason to pursue it.

The Marketplace prep checklist lives outside this runbook — it is a
joint product/legal/operations effort. Link to Slack's
[Marketplace requirements](https://api.slack.com/start/distributing)
when the time comes. The technical pieces (privacy-policy URL,
support email, `distribute_to_marketplace` toggle in the install row)
are already plumbed but unused until Marketplace listing is approved.

## 7. Tenant Socket Mode opt-in (operator-driven)

If a tenant requires Socket Mode (firewall blocks inbound HTTPS), set
`install_metadata.transport = "socket_mode"` on their install row:

```sql
-- replace <install_id> with the tenant's chat_org_installs.id
UPDATE chat_org_installs
SET    install_metadata = json_patch(install_metadata, '{"transport":"socket_mode"}')
WHERE  id = <install_id>;
```

The supervisor reads this setting on next spawn. Note: as of M4 the
production Socket Mode WebSocket pump is a stub (returns
`SlackError::Invalid("not implemented yet")`). The first tenant
request will trigger the real implementation (see
`crates/ah-bot-manager/src/adapters/slack/socket_mode.rs` for the
TODO marker).

## Appendix A: Webhook URL conventions

A Slack app has one Events API request URL and one Interactivity
request URL, shared by every workspace that installs it:

```
${AH_PUBLIC_BASE_URL}/api/v1/chat/slack/webhook
```

The URL carries no per-install segment. The AH server first checks
`X-Slack-Signature` (HMAC-SHA256 over `v0:<ts>:<body>` with the app's
signing secret, timestamp within five minutes), then answers a
`url_verification` challenge without consulting any install, and
otherwise resolves the install from the payload's `enterprise_id` and
`team_id` (for an interaction, the `team` and `enterprise` of the
payload). A delivery for a workspace with no active install is
acknowledged and dropped. No install's revocation affects another
workspace's deliveries.

## Appendix B: Slash-command form fields

When a user runs `/ask` (or any other registered command), Slack
POSTs `application/x-www-form-urlencoded` to
`${AH_PUBLIC_BASE_URL}/api/v1/chat/slack/slash-commands`. AH
resolves the install via `(enterprise_id, team_id)` per the M4
Enterprise Grid resolution chain (`find_by_event`), verifies the
signature, and feeds the synthesized event into the dispatcher's
slash-command path.

## Appendix C: Acceptance criteria summary

The canary (Section 4) is the verification artifact. It is GREEN
when all ten steps succeed against a real test workspace. Re-run
the canary whenever any of the following change:

- The Slack OAuth scopes (manifest edit).
- The webhook signature verification logic.
- The `find_by_event` install-resolution chain.
- Any DB migration touching `chat_org_installs`, `chat_user_bindings`,
  or `chat_room_bindings`.
