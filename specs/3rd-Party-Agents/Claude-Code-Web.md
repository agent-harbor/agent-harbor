# Claude Code for Web — Integration and `ah cloud`

<!-- cspell:ignore thos oder -->

> This document describes Anthropic's **cloud-based asynchronous coding agent** accessible at claude.ai/code, what Agent Harbor can read and drive without a browser, and the `ah cloud` surface built on it. For the local CLI tool, see [Claude-Code.md](Claude-Code.md). Other cloud agents: [Cloud-Coding-Agents-Summary.md](Cloud-Coding-Agents-Summary.md).

## Overview

Claude Code for web runs tasks in Anthropic's cloud sandbox. It connects to GitHub repositories and can clone, edit, test, commit, push a `claude/<slug>-<6 chars>` branch and open pull requests. Sessions are created from the web UI, the mobile app or `claude --cloud`, and can be teleported into a local CLI (`claude --teleport <id>`).

- **Website**: <https://claude.ai/code>
- **Environment**: Anthropic cloud sandbox (`environment_kind: anthropic_cloud`); self-hosted environments (the CLI option `--environment`) exist too.
- **Subscription**: Claude Pro or Max. Usage is charged to the account's weekly and five-hour windows.
- **GitHub**: the Claude GitHub app is installed per organisation and repository, and each claude.ai account connects its own GitHub identity (`https://claude.ai/code/onboarding`). An account without that connection can start sessions that work and commit locally, but whose push stops at an "attach the repository with push access" approval answerable only in the web UI.

## Verified programmatic surface (2026-11-19)

Verified against Claude Code 2.1.322 (binary inspection) and live, read-only, with a full login on macbook-2012 (HTTP 200 on every call below). The earlier assumption that cloud sessions need browser automation is wrong for everything except the items listed under [What still needs the web UI](#what-still-needs-the-web-ui).

### Credentials

| Credential                                                                            | `claude --cloud` / teleport              | Cloud-session HTTP API                  |
| ------------------------------------------------------------------------------------- | ---------------------------------------- | --------------------------------------- |
| Full `claudeAiOauth` login with scopes `user:profile` and `user:sessions:claude_code` | works                                    | works with the access token as a bearer |
| `claude setup-token` value (`user:inference` only)                                    | fails: `Unable to get organization UUID` | not usable                              |

`claude` also reads `CLAUDE_CODE_OAUTH_TOKEN`, `CLAUDE_CODE_OAUTH_REFRESH_TOKEN`, `CLAUDE_CODE_OAUTH_SCOPES` and `CLAUDE_CODE_OAUTH_CLIENT_ID` from the environment. Binary inspection of 2.1.322 (2026-11-23): only `claude auth login` reads the refresh-token variables. It requires `CLAUDE_CODE_OAUTH_SCOPES` with them, refreshes the token once without a browser, fetches the profile and stores a full login in its `CLAUDE_CONFIG_DIR`. A plain `claude` or `claude --cloud` ignores them. Whether a vault-held refresh token plus the full scope list yields a working `--cloud` login this way is **unverified live** and is milestone CLD-M1's first test. Agent Harbor's own route mints and materializes the login without giving the CLI the refresh token ([Credential-Minting-and-Sync.md § Full-Login Consent Mint and Custody](../Credential-Minting-and-Sync.md#full-login-consent-mint-and-custody-cld-m1)).

#### Passkeys and trusted devices

Agent Harbor's automation browser profiles use no passkey and enroll no trusted device (operator decision, 2026-11-26). The operator's own browser profiles may be driven for Claude Code web writes; there the operator signs in with their own passkey whenever claude.ai asks for a recent sign-in (operator, 2026-12-10; CLD-AREQ22). Unattended re-login is the email magic link from the account's own sign-in mail, read from Apple Mail on the host that holds the browser profiles (CLD-AREQ6); no TOTP seed, passkey or other second factor is stored or enrolled.

claude.ai has no passkey sign-in: its sign-in page offers Google, Apple and the email link or code. The passkey Claude offers to create is a **Trusted Devices** credential, listed under Trusted devices in claude.ai settings, which Claude Desktop requests after login as device proof for Remote Control and cloud sessions. The 2.1.322 binary holds `bridge_trusted_device_enroll`, `tengu_sessions_elevated_auth_enforcement` and `require_trusted_devices`, and the refusal codes `untrusted_device` and `no_device_proof`.

If Anthropic enforces trusted devices on an account, its requests from a launch host are refused with one of those codes. That refusal is a named failure of its own, never an expired login, and no re-login is attempted, because a new login on the same untrusted host is refused the same way:

- the OAuth code exchange, profile and held refresh report `trusted-device-required` (`FullLoginError::TrustedDeviceRequired`, and the held-login code `remote_proxy_held_credential_trusted_device_required`, shown as `held: trusted device required (<code>)`), and the refresh keeps the stored login;
- the cloud-session client reports `trusted_device_required` (exit status 11), checked before the 401 rule, and `ah cloud watch` stops on it as it does on a lost login.

A refusal is recognised by a JSON string value (at most four levels deep), or a whole plain-text body, equal to one of the two codes; the live wire shape is unverified. Enrolling a trusted device would need a new operator decision.

### Endpoints (base `https://api.anthropic.com`)

Headers: `Authorization: Bearer <access token>`, `anthropic-version: 2023-06-01`, `anthropic-client-platform: cli`.

| Call                                                             | Gives                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| ---------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /v1/code/sessions`                                          | `{data, next_cursor, resume_token}`; per session `id`, `title`, `status` (`active`/`archived`), **`worker_status` (`running`, `idle`, `requires_action`)**, `status_bucket`, `status_line` (a one-line summary of the current step), `last_event_at`, `created_at`, `updated_at`, `user_message_count`, `unread`, `tags`, `environment_kind`, `config.sources` (repo and revision), `config.outcomes`, `external_metadata` (`current_branches`, `context_usage`, `task_summary`, `rate_limit_info`, `turn_handoff`) |
| `GET /v1/code/sessions/{id}`                                     | the same, plus `session_url`, `requires_action_details[_list]` (the pending approval), `post_turn_summary`, `connection_status`                                                                                                                                                                                                                                                                                                                                                                                     |
| `GET /v1/code/sessions/{id}/events?sort_order=asc\|desc&cursor=` | `{data:[{sequence_num, event_type, payload, created_at, source, sent_by_account_id, event_id}], next_cursor}`. Payload types seen: `user`, `assistant`, `system` (`task_started`, `task_updated`, `task_notification`, `background_tasks_changed`), `control_request` (`can_use_tool`: a pending tool approval), `rate_limit_event`, `env_manager_log`                                                                                                                                                              |
| `POST /v1/code/sessions/{id}/events` `{events:[…]}`              | queues a user message (what `claude -p … --cloud <id>` does); the CLI answers a `control_request` with a `control_response` event through the same call (answering an approval this way **works live**: 2026-12-10, `ah cloud approve` on m1-mini)                                                                                                                                                                                                                                                                  |
| `GET /v1/code/sessions/watch`                                    | a `text/event-stream` resumed with `Last-Event-ID` (read from the binary on 2026-11-23); not called live                                                                                                                                                                                                                                                                                                                                                                                                            |
| `POST /v1/code/sessions/{id}/archive` `{}`                       | archives the session (read from the binary on 2026-11-23); not called live                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `GET /api/oauth/organizations/{org}/sync/github/auth`            | `{is_authenticated, auth_source}`: the claude.ai account's GitHub connection; header `x-organization-uuid` (read from the binary on 2026-11-26, `checkGithubTokenSynced`); not called live                                                                                                                                                                                                                                                                                                                          |
| `GET /api/oauth/organizations/{org}/code/repos/{owner}/{name}`   | `{repo: {default_branch, …}, status: {app_installed}}`, `status` null when undetermined; a 401 with `error.details {error_code: auth_required, type: github}` when GitHub is not connected, a 404 `github_resource_not_found` for an unseen repository (read from the binary on 2026-11-26, `checkGithubAppInstalled`, the call `claude --cloud` makes before it creates a session); not called live                                                                                                                |

The `rate_limit_event` payload carries `rate_limit_info.unifiedWindows.{five_hour,seven_day,seven_day_overage_included}` with `utilization` (0 to 1), `resetsAt` (epoch seconds) and `status`: **per-account usage headroom, read from any live session of the account, with no hub involved**.

`claude --cloud` itself needs a pty (`Error: --cloud requires an interactive terminal` otherwise), an already trusted working directory, and checks the GitHub app for the directory's repository before creating the session. It prints `Created cloud session: <title>`, `View: <url>`, `Resume with: claude --teleport <id>`; creating a session over the HTTP API directly is **unverified** (CLD-M2 decides whether `ah cloud launch` keeps the pty route).

### What still needs the web UI

1. The first interactive login of an account (until CLD-M1 shows a refresh-token route), and the GitHub connection of an account (`/api/oauth/organizations/<org>/sync/github/auth` and `…/code/repos` exist in the CLI; whether they complete the connection without the browser is unverified).
2. Deleting a session. Archiving has an endpoint in the binary (`POST …/archive`, see [Design](#request-shapes-read-from-the-21322-binary)); it is still to be called live.
3. Anything the endpoints above turn out not to expose, found by CLD-M2; only then does `ah browser` drive claude.ai.

## Requirements: `ah cloud` (CLD-AREQ)

Operator decisions of 2026-11-19 are marked (operator).

- **CLD-AREQ1 Registry.** Agent Harbor keeps one record per cloud session in the hub's store (and a local fallback store): session id, URL, account, repository and revision, branch(es), batch id, issue or task key, launch host, state, timestamps, last event sequence. Nothing is kept only in a text file.
- **CLD-AREQ2 States.** Fixed states derived from the API, not from the screen: `running`, `waiting-approval` (`worker_status = requires_action`; the pending tool and command are recorded), `waiting-limit` (a `rate_limit_event` with `status` other than `allowed` and the last turn ended), `waiting-github` (the attach-repository approval), `capacity-refused` (the last launch or message after it was refused a sandbox: an `env_manager_log` event with `step_id = provision`, `step_status = failed` and `provision_limit_category = org_container_limit`; the message did not run, so it is retried when the account has room, and the session is never counted finished), `idle` (idle with no pending request), `finished` (idle and a branch or the task's declared outcome delivered), `archived`, `failed`. The mapping is one tested function; unknown values map to `unknown` and raise a fleet-attention item.
- **CLD-AREQ3 Commands.** `ah cloud launch | list | status | log | send | approve | archive | teleport | land`, all `--json`-capable. `list` and `status` read the API; `log` prints the event stream (assistant text, commands, results) with `--follow`; `send` posts a user message; `approve` answers a pending `can_use_tool` request only when the repository's policy allows it and records who approved what; `teleport` opens the session in a tmux pane for an operator and is never needed for reading.
- **CLD-AREQ4 Events.** State transitions are events into the coordinator and fleet-attention (waiting-approval, waiting-limit, waiting-github, finished, failed, silent for longer than a configured time). A batch is complete when each of its sessions is `finished`, `archived` or `failed`.
- **CLD-AREQ5 Preflight.** Before a batch, per account: login valid with the full scope; GitHub connected; the Claude app reaches every repository of the batch; a test session pushes `claude/canary-<account>` in the operator's designated canary repository (`cloud.preflight.canary-repository`, a private repository with the Claude GitHub app installed; `agent-harbor/ah-cloud-canary` on this fleet), and the preflight then deletes that branch from the launch host with the host's own git credentials, because cloud sessions cannot delete branches or push tags (their GitHub proxy refuses both; measured in the November 2026 manual run); usage headroom (the account's `unifiedWindows` against the batch size). Any failure stops the batch for that account and names the failing check. The check is one command, `ah cloud preflight --account A --repos R…`, and `launch` refuses without a passing preflight no older than a configured age.
- **CLD-AREQ6 Logins without the operator (operator).** The vault holds each account's full login (refresh token) and refreshes it unattended; the interactive login happens once per account, through an AH-managed browser profile ([Credential-Minting-and-Sync.md](../Credential-Minting-and-Sync.md) CDP consent flow, extended to the full-login scopes). Re-login on expiry, and the fresh sign-in claude.ai can demand before its consent page (`claude.ai/login?reauth=1…`, seen 2026-12-10), use the email magic link. The link is read from Apple Mail on the operator's Macs: on the host that holds the browser profiles, or on another fleet Mac whose Mail.app receives the account's mail, read there over ssh, read-only and in place (operator, 2026-12-09: "you can use the login flow through magic links by reading the emails from my Apple Mail inboxes"; 2026-12-10: "m4 might have already synced email btw", "You can restart the Mail app on m4 if necessary"). Measured on 2026-12-10, the sign-in mail of addresses that never reach m1-mini's Gmail arrives in m4's Mail.app within seconds. Only a mail from Claude's sign-in sender, addressed to that account (`To:`, which the DKIM signature covers), received after that flow's own request, is used, and its link only once. The hub's login-mailbox forwarding and the IMAP read ([Email-Login-Link-Forwarding.md](../Email-Login-Link-Forwarding.md)) stay the channels for hosts without Mail.app. The Apple Mail read is designed in [Email-Login-Link-Forwarding.md § Apple Mail read (CLD-M8)](../Email-Login-Link-Forwarding.md#apple-mail-read-cld-m8). TOTP seeds are not stored. No passkey is used and no trusted device is enrolled; a trusted-device refusal is a distinct failure, not an expired login ([§ Passkeys and trusted devices](#passkeys-and-trusted-devices)). Launch hosts take the login from the vault into a per-account `CLAUDE_CONFIG_DIR` and never use the default `~/.claude`.
- **CLD-AREQ7 Launching.** Any strong executor holding the account's vault login may launch (operator). Launches go through one launcher per host that owns the pty, the trusted working directory, a per-host concurrency and spacing limit (default: one launch per 20 seconds, at most one in flight, refuse above a load threshold) and the record in CLD-AREQ1. Clones are shared (one clone per repository per host, not per session): the session starts from the remote's revision and needs no local checkout beyond the git remote.
- **CLD-AREQ8 Several repositories.** A session can push only to what its environment attached. `ah cloud launch --repo A --repo B` attaches several repositories when the API or `--cloud` allows it (CLD-M2 measures); otherwise the session writes a patch bundle beside its issue and `ah cloud land` applies it.
- **CLD-AREQ9 Landing.** `ah cloud land <session>` fetches the session's `claude/*` branch (or applies its patch bundle) in a checkout on the executor, runs the repository's pre-push gates, and pushes to the landing branch under the repository's rules, never force and never bypassing hooks; it reports each step in the registry.
- **CLD-AREQ10 Account depletion policy (operator: any account, drained in order; several at once, cloud-mgr 2026-12-10 under the operator's goal of consuming expiring resets).** The launcher drains several usable accounts (preflight passed, `waiting-limit` not set) at once, each with as many running sessions as brings it to its limit before its grant expires, sized from the measured consumption per running session (operator, 2026-12-10: "I think you should do more than 20 sessions per account in oder to drain them fast enough"); the only cap is what the account and the launch path can sustain. Each account runs at most its organization's container limit of sessions at once (measured 2026-12-10: 18 on zk-metacraft, 7 on admin-codetracer). A launch or follow-up past it is refused at provisioning (`capacity-refused`, CLD-AREQ2) and retried when the account has room, so the running target per account is that limit less one. Accounts holding a banked reset that expires within the drain horizon (default 24 h, configurable) come first, soonest expiry first (CLD-AREQ17); the rest follow the soonest `seven_day.resetsAt` among accounts with headroom above a floor, tie-broken by lower utilization. An account stays busy until its five-hour or weekly window reaches the floor. Utilization is read from the sessions' `rate_limit_event`s and `ah account-limits`; a stale reading (older than 15 minutes) is refreshed by a probe session, never assumed.
- **CLD-AREQ11 Waiting states.** `waiting-limit` sessions get a follow-up (`send "resume after the limit"`) once the reset time passed; a session is done only when every ledger its work touched is up to date (the issue record's status with the landing commit, the milestone's notes and evidence, the task's own ledger and any index the repository keeps), and a done session is then archived in the Claude Code web UI (operator, 2026-12-10: "when you consider a session done, make sure that its ledger files are fully up to date and archive it in the Claude Cloud UI"); every approval a session asks for is given, whatever its kind (attaching a further repository with `add_repo`, a tool permission, anything else), allow-once where the card offers it, and an expired request is re-asked with a follow-up (operator, 2026-12-10: "I notice that sometimes sessions got stuck on an approval prompt to add extra repos to the repo. You should always approve this", then "I see some approval prompts ending up in red (is thos unapproved?). My request was that everything should be approved"); a session waiting for input is answered by its manager from the governing spec, or, where the spec does not settle it, told to take its own recommended option and record it as a proposed decision for the owner, so that it finishes (the operator asked for the old sessions to be driven to completion, 2026-12-10); work resting on a proposed decision lands when the decision is local to one issue and reversible, and waits for the owner when it is a product decision (a roadmap, a policy, a wire format, an architecture, removing a feature); every message to a session that was started before the current campaign begins with the campaign's git rules, which override any landing step the session was given earlier or reads in the repository's AGENTS.md: it pushes only its own `claude/*` branch, never a landing branch, and checks its diff against the current remote before pushing (2026-12-10: resumed November sessions pushed 36 commits straight to landing branches, one from a stale tree that deleted 261 files of landed work); `waiting-approval` sessions are surfaced with the pending command, answered by `approve` under the policy, or handed to fleet-attention.
- **CLD-AREQ12 Web fallback.** Where the API lacks something CLD-M2 lists, `ah browser` with the account's managed profile reads or does it, through the `ah ask --service claude --browser-profile` machinery of [Browser-Session-Migration.md](../Browser-Session-Migration.md); no scraping is used for anything in the table above.
- **CLD-AREQ13 Credentials stay put.** The cloud-session API is not added to the remote LLM proxy's path allowlist: devices never hold an account's cloud-session power; launching executors read the login from the vault under the same single-holder lock and journal as other held logins.

Operator decisions of 2026-12-10 (the request of 2026-12-09: "I have plenty of Claude Code accounts with available resets that are about to expire. All of them are accessible through browser profiles on the m1-mini computer. […] Our goal would be to consume the resets before they expire by launching and completing outstanding cloud tasks", and "The highest priority work is getting our cloud accounts under control") are marked (operator); the others were set by `cloud-mgr` under that goal.

- **CLD-AREQ14 Account inventory.** One record per cloud account links its hub label, its claude.ai email, the operator's source browser profile, its AH-managed profile, its full-login label (a parallel `<label>-cloud` account beside the proxy's setup-token account, which stays untouched; `cloud.accounts.<label>-cloud.limits-account` names the hub account) and its account fingerprint, with the state of each step: web session, full login, GitHub connection, preflight, banked-reset reading. The accounts in scope are the hub's active Claude accounts plus the browser profiles the operator names (2026-12-10: the 27 active accounts and the profile "Simeon Paunov"). _Rationale:_ 28 accounts cannot be driven from profile names and memory, and a profile's name says nothing reliable about its account. _Observation:_ `ah cloud accounts --json` lists one row per account with every link filled or the missing one named.
- **CLD-AREQ15 Sessions automation can keep.** Automation relies only on a claude.ai web session that claude.ai has confirmed in the automation browser, whether it was started there by the email link or imported from the operator's browser and then confirmed signed in. A session claude.ai treats as unbound is replaced through the email link before a web step needs it; the full login's refresh token, not the web session, carries the account between web steps. _Rationale:_ claude.ai binds web sessions to the browser (`__Host-sessionBinding`, `__Host-sessionBindingMiss`) and may stop honouring copies. _Observation:_ per account, the inventory shows `born-here` or `imported-confirmed`, the time of the last signed-in probe and any binding miss seen.
- **CLD-AREQ16 One GitHub identity (operator).** Every account's claude.ai GitHub connection is to the GitHub user `zah`. A missing or different connection is detected by the preflight and repaired without the operator, by carrying `zah`'s GitHub session from the operator's default browser profile into the automation profile for the connect step only and removing it afterwards. _Rationale:_ sessions cannot push without it, and one identity keeps every push attributable. _Observation:_ the preflight passes `github` for every account and names the connected login.
- **CLD-AREQ17 Banked resets are not wasted (operator).** No banked reset expires unused while cloud work was queued and its account could have been drained first. A claim is made only when all of these hold (operator, 2026-12-10):
  - cloud sessions can be started ("Don't reset accounts before you have the ability to start sessions");
  - the account is at its limit ("you should not reset any account that's not on the limit");
  - its natural reset is more than 4 hours away ("don't reset accounts that are going to be reset anyway in 4 hours or less");
  - cloud work is queued.

  Accounts whose grants expire soonest are drained first (CLD-AREQ10), so that they reach their limit before the grant expires. An account without a 5-hour cap can be spent in about 4 hours with hundreds of sessions (operator: "I guess you have a chance to fully spend an account otherwise in 4 hours by creating hundreds of tasks in it (if it doesn't have 5 hour limit)"). Every claim attempt and its answer are recorded. Measured on 2026-12-10, three claims through claude.ai's web session (the usage page's "Reset for free", one click, no confirmation; `POST https://claude.ai/api/organizations/<org>/reset_rate_limits`, answered 200): the claim zeroes the window it clears without moving its `resets_at`, the grant's `resets_left` drops, and a cooldown of about 2 minutes follows. _Rationale:_ resets vanish at expiry, and a claim is irreversible and must be explainable (operator: automation claims "only when the account is drained … and cloud work is queued, every claim logged"). _Observation:_ the claim log lists, for every claim, the account, grant, trigger, queue depth and answer; a daily report lists the resets that expired unused, and why.

- **CLD-AREQ18 Cloud task queue (operator).** The operator adds cloud tasks to one durable queue at any time: the repositories, a prompt or an issue, a priority and optionally an account. Batches are drawn from the queue; a task runs at most once unless it is re-queued, and its session and outcome are recorded against it. A task may also be a milestones-file driver: the same brief a fleet driver gets, with its goal (operator, 2026-12-10: "treating the cloud instances that you are going to create as drivers for milestones file is perfectly fine I think (using the same prompt, setting a goal, etc)"). _Rationale:_ keeping every account busy needs a supply the operator refills without opening a session (operator: "I'll keep adding tasks, so we can pump out useful work as fast as possible"). _Observation:_ `ah cloud queue list --json` shows each task's state and session; a task added while the supervisor runs is launched with no further action.
- **CLD-AREQ19 Unattended operation.** For days at a time, the host that holds the browser profiles and the full logins keeps every usable account busy from the queue without the operator: it refreshes and re-logs in logins, renews preflights, launches, watches, follows up limits, claims resets under CLD-AREQ17 and lands finished work under each repository's rules. It asks only for what automation cannot do (a human check, an approval outside policy), through fleet-attention. Each account's cloud environment carries the settings the fleet's repositories need, among them the setting that keeps AI attribution trailers out of commits (the November run showed that a prompt rule alone does not). The environment is a dedicated one named `ah-cloud`, never the account's Default: Full network access, a minimal setup script (attribution off and the session rules) and no default repository. Toolchains come from the repositories' own Nix dev shells, or from a restored Reprobuild repo-set bundle, a pre-populated Nix store, never from packages installed by other means (operator, 2026-12-10: "what we want to do is pre-populate the nix cache, not install packaged through other methods (since the nix dev shells will download/build them again anyway)"; measured the same night: the reprobuild bundle restores in about 1.5 min and `just test-package` then passes). _Rationale:_ the operator is away while resets expire. _Observation:_ a 72-hour soak shows launches continuing across five-hour resets, at least one re-login and one claim, every operator request in fleet-attention, and no silent stall longer than `silent-after`.
- **CLD-AREQ20 Cloud and web sessions are ACP agents (operator).** Agent Harbor wraps each provider's cloud or web session as an ACP agent: an adapter process speaks the agent side of ACP ([ACP.md](../ACP.md)) and drives the provider underneath, Claude Code for web through the cloud-session API of this spec and the chat providers of `ah ask` (ChatGPT/Codex web, Gemini, Grok, Claude.ai chat) through their WebUI automation. `session/new` starts a provider session (or `session/load` attaches to one), `session/prompt` sends a user message, the provider's events stream back as `session/update` (assistant text, tool calls and their results, plans, status and limit changes), and a pending provider approval becomes `session/request_permission`. Every ACP client (Agent Harbor's sessions, TUI and WebUI, `ah acp client`, editors, scripts) then drives a cloud session the way it drives a local agent. _Rationale:_ rich interaction with cloud sessions through one protocol instead of one command per provider and action (operator, 2026-12-10: "the most promising way of getting rich interaction support for the cloud sessions is building something similar to ah ask that will be able to directly consume events and send prompts to the cloud sessions. One interesting powerful abstraction is framing the cloud automation as an ACP agent"; asked, the operator chose this shape: the automation is the ACP agent, Agent Harbor's ACP client side drives it). _Observation:_ an ACP client (`ah acp client` against the adapter, for one account) starts a session in the canary repository, sends a follow-up prompt, receives the assistant's text and a tool-call update, answers a permission request, and sees the session end, with no `ah cloud` subcommand involved.
- **CLD-AREQ21 Level-triggered attention for unfinished work (operator).** Whoever manages the cloud fleet, the supervisor and the manager agent alike, is told about every piece of unfinished work again at every check until it is resolved, not once at the moment its state changed. That covers:
  - every session waiting for input, approval or its limit;
  - every failed or silent session;
  - every finished branch not yet landed;
  - every queued task not launched while an account has headroom;
  - every account that is not ready;
  - every banked reset that is close to expiry.

  Each item carries its age and the action it waits for; the list stays short by grouping. _Rationale:_ with hundreds of sessions at once, an event that was missed or only partly acted on must not drop out of sight (operator, 2026-12-10: "You have to prepare yourself for managing hundreds of sessions concurrently. You'll need tools that work like level-triggered notifications for uncompleted work (your to-do list perhaps, but you might exhaust it)"). _Observation:_ `ah cloud attention --json` lists every unresolved item with its age at every run; an item leaves the list only when it is resolved; a run after a dropped notification still shows the item. The list is ranked:
  1. a positive wait (a question, an approval or a dialog);
  2. a login or limit block;
  3. an input typed but never submitted;
  4. no progress while working (60 min), or while waiting on its own background work (150 min);
  5. a turn ended with nothing set to resume it (10 min, or 3 min for a manager's own drivers);
  6. dead;
  7. informational.

  A session waiting on its own monitors or background shells is not listed. Cloud sessions add a silent-after of 30 min and a watcher-staleness item, so that a dead poller is never mistaken for a quiet fleet (stall-detection measurements of 2026-12-10).

- **CLD-AREQ22 Launching through the operator's own browser (operator).** An account may have no full login. Its consent is hCaptcha-gated, and Agent Harbor never bypasses it. claude.ai/code also refuses writes from browsers it does not trust (403 "needs a recent sign-in", whose remedy is registering the browser as a trusted device).

  For such an account, cloud sessions are created and followed up, and environments written, through the operator's own browser profile:
  - one dedicated window per account, driven through the browser's script interface (on macOS, Chrome's AppleScript `execute javascript`, which the operator enables);
  - the operator's other windows and tabs are never touched;
  - no window is raised or focused while the operator is signing in;
  - when claude.ai asks for a recent sign-in before a write, the operator does it by hand;
  - reads (session list, state, events) go through the automation profiles' web session, which claude.ai serves without a recent sign-in.
  - a step that needs the page rendered (the operator's sign-in, anything clicked in the UI) needs an unlocked screen, since a locked macOS session renders nothing in its windows: it pauses while the screen is locked and resumes after, without spending a launch's retries (2026-12-10: the screen locked after 10 idle minutes and stopped every rendered step). Requests made from the page's JavaScript need no rendering and run with the screen locked (2026-12-10, § Design: launching through the operator's browser (CLD-M15)); meanwhile accounts with a full login launch through the CLI route.

  _Rationale:_ both automated routes stop at gates that Agent Harbor does not bypass, and the operator chose this route on 2026-12-10, after both had stopped. _Observation:_ a queued task is launched in the account's `ah-cloud` environment and confirmed running through the read API, and no other window or tab of the operator's browser changed.

- **CLD-AREQ23 Waiting sessions are driven autonomously (operator).** The operator, 2026-12-10 (verbatim): "I think the key for the success here is locating which sessions need input, approval clicks, etc and driving them as autonomously as possible by relying on the specs and internet research to design solutions that are well aligned with our current goals and approaches".

  Whoever manages the cloud fleet finds every session that waits (CLD-AREQ21's list). It compares the sources (the API listing, the watcher, the web reads); a session that one source misses is a defect to file. It answers each one without waiting for the operator:
  - an approval is given (CLD-AREQ11);
  - a question that a committed spec or decision settles is answered by quoting it;
  - any other question is researched (the governing specs, the codebase's established approaches, prior art and best practice on the web) and answered with the option that best serves the operator's current goals, sending the reasons and sources with it;
  - a product decision (a roadmap, a policy, a wire format, an architecture, removing a feature) is researched and proposed the same way. It is recorded as proposed for the owner, and the session carries on with it on its own branch, which waits for the owner before it lands (CLD-AREQ11).

  Every answer is logged with its kind and its basis (spec path@sha, or the sources). _Observation:_ within 15 minutes of a session starting to wait, it has an answer, an approval or a recorded reason, and the answer log names the basis of each answer.

## Design: API client, states, registry, `list` / `status` / `log` / `send` (CLD-M2)

How CLD-AREQ1 to CLD-AREQ3 are built for `list`, `status`, `log` and `send`. The CLD-M2 driver wrote this section on 2026-11-23. A requirement it does not settle is marked **open**. The answer goes to `cloud-mgr`.

### Request shapes read from the 2.1.322 binary

These shapes were read from the 2.1.322 bundle on 2026-11-23. They are **binary-verified only**: none of them was called live unless the endpoint table above says so.

- **Headers.** Every call sends `Authorization: Bearer <access token>`, `Content-Type: application/json`, `anthropic-version: 2023-06-01`, `anthropic-client-platform: cli` and a `User-Agent`. No `anthropic-beta` header is sent.
- **Session ids** match `^(?:session|cse)_[A-Za-z0-9_-]+$`. The client refuses any other id before it makes a request, so an id is never interpolated unchecked into a path.
- **List** is `GET /v1/code/sessions?limit=100[&statuses=<s>…][&cursor=<c>]`. The client follows `next_cursor` until it is absent, and drops an id it has already seen. The CLI does the same, stopping after 10 pages.
- **Get** answers the session object either bare or wrapped as `{"session": {…}}` or `{"response_shape": {…}}`. The client accepts all three. Answers: 404 means not found, 401 means the login expired, and 400 means an invalid session id.
- **Events** is `GET …/events?sort_order=asc|desc[&limit=n][&cursor=c]`.
  - A page lists its events in the requested order.
  - The `cursor` value comes from the previous page's `next_cursor`. An ascending walk ends at a page with no `next_cursor`, at a page with empty `data` whatever its `next_cursor` says, and at a page with no event beyond what was already seen (after the first page, the highest `sequence_num` the walk read; on the first page of a walk resumed at a cursor, the sequence it resumes after). The live `next_cursor` is the page's last `sequence_num` (below), so the end of a stream may answer an empty page with the same cursor again, or no cursor; the real last page was never captured. Only a page that brought newer events and then names a cursor the walk already used is an error (a looping listing).
  - `sequence_num` grows by one per event in a session. A client resuming from a recorded `last_event_seq` reads in ascending order and skips any event at or below it.
  - Live (read-only `GET`s of 2026-11-23): `sequence_num` is a **digit string** on the wire (`"16"`), numbered contiguously from `"1"` in each session, and a page's `next_cursor` is its last event's `sequence_num` (ascending pages of 15 end at `"15"`, `"30"`, `"45"`; a descending page of 665…656 gives `"656"`). The client still treats the cursor as opaque and reads a number as well as a digit string. A page also carries a `resume_cursor`, which the client does not use.
- **Sending a user message** is `POST …/events` with the body `{"events": [{"payload": P}]}`.
  - `P` is `{"uuid", "session_id", "type": "user", "parent_tool_use_id": null, "message": {"role": "user", "content": <text>}}`.
  - The answer is 200 or 201 with `{"results": [{"sequence_num", "duplicate"?}]}`.
  - `uuid` is a fresh v4 UUID per send. `duplicate: true` means the server already held that uuid, so a retry of the same send is safe.
  - A session bound to a device answers 403 to an unsigned event, and the CLI then re-sends it signed. `ah cloud send` does not sign. It reports that 403 as `device_bound_session`.
- **Archiving** is `POST /v1/code/sessions/{id}/archive` with the body `{}`. It is present in the binary, which corrects "none found in the CLI" under [What still needs the web UI](#what-still-needs-the-web-ui). It is not called live; that waits for the cleared account.
- **Watching** is `GET /v1/code/sessions/watch?include_trigger_sessions=true&exclude_tags=-`. It is a `text/event-stream` (server-sent events) answer that resumes from `Last-Event-ID`. It is not called live.
- **Answering an approval** sends a `control_response` event the same way: `{"type": "control_response", "response": {"subtype": "success", "request_id", "response": {"behavior": "allow"|"deny", …}}}`. `ah cloud approve` (§ Design: events and waiting states (CLD-M4)) sends it. Verified live on 2026-12-10: `ah cloud approve` answered the `add_repo` and `get_environment` approvals of live sessions on m1-mini.

### Fields the state mapping reads

The binary column is what the 2.1.322 bundle shows. The live column is what read-only `GET`s answered on 2026-11-23: the session rows count all 71 sessions of the account, and the `control_request` row comes from the event streams read that day.

| Field                                        | Values seen in the binary                                                   | Values seen live (71 sessions, 2026-11-23)                                                                                                         |
| -------------------------------------------- | --------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| `status`                                     | `active`, `archived`, `paused`, `failed`                                    | `active` (71)                                                                                                                                      |
| `worker_status`                              | `running`, `idle`, `requires_action`, absent or `WORKER_STATUS_UNSPECIFIED` | `idle` (71)                                                                                                                                        |
| `status_bucket`                              | `working`, `blocked`, `completed`, `failed`                                 | `blocked` (63), `completed` (8); `review_ready` on an idle worker (2026-12-10: the session marked its work ready for review, rule 8)               |
| `connection_status`                          | `disconnected`                                                              | `disconnected` (71)                                                                                                                                |
| `environment_kind`                           |                                                                             | `anthropic_cloud` (71)                                                                                                                             |
| `post_turn_summary.status_category`          |                                                                             | `need_input` (63, exactly the `blocked` sessions), `completed` (8). The list has it under `external_metadata`; a single read also at the top level |
| `external_metadata.pending_action`           | `{tool_name, request_id}`                                                   | none seen                                                                                                                                          |
| `external_metadata.rate_limit_info.status`   | `allowed`, `allowed_warning`, `rejected`                                    | `allowed`, `allowed_warning`                                                                                                                       |
| `rate_limit_info.rateLimitType`              |                                                                             | `five_hour`, `seven_day`, `seven_day_overage_included`, each also a `unifiedWindows` entry `{utilization, resetsAt, status}`                       |
| `external_metadata.current_branches`         | the branches the session has pushed                                         | an object whose values are the branches (`{"": "claude/…"}`) in 70 sessions, a string in one. A list is accepted too                               |
| `control_request` events (`request.subtype`) | `can_use_tool`                                                              | `initialize`, `set_permission_mode`, `register_repo_root`, each answered by a `control_response` with the same `request_id`; no `can_use_tool`     |

A malformed session id answers 400 with an `invalid_request_error`, which the client maps to `invalid_session_id`.

### Access token

The client takes an access token from a `TokenSource`:

- the `CLAUDE_CODE_OAUTH_TOKEN` environment variable, used only when `--claude-config-dir` is not given (an explicit directory names the account, so an ambient token for another account is never used with that directory's label);
- or `<config dir>/.credentials.json` → `claudeAiOauth.accessToken`, where the config dir is `--claude-config-dir`, else `CLAUDE_CONFIG_DIR`, else `~/.claude`.

The account label (`oauthAccount.emailAddress`) is read from `.claude.json`, which Claude Code keeps outside its default config dir: with an explicit config dir (`--claude-config-dir`, else `CLAUDE_CONFIG_DIR`) it is `<dir>/.claude.json`; with the default `~/.claude` it is `~/.claude.json`, and `~/.claude/.claude.json` is read only when `~/.claude.json` is absent.

A token past its `expiresAt` is refused with `login_expired` before any request. A 401 maps to `login_expired` too. **The client never refreshes a login.** Refreshing rotates the refresh token, which belongs to the holder (CLD-AREQ6 and CLD-AREQ13; the vault route is CLD-M1). The token never appears in `Debug` output, logs, errors or the registry.

On a launch host the directory comes from the vault: `ah credentials materialize <ACCOUNT> --claude-config-dir <dir>` writes the held full login's current access token (refreshed first under the held-login lock when it expires within 30 minutes) with a placeholder refresh token, and `ah cloud … --claude-config-dir <dir>` reads it ([Credential-Minting-and-Sync.md § Full-Login Consent Mint and Custody](../Credential-Minting-and-Sync.md#full-login-consent-mint-and-custody-cld-m1)). A materialized directory's `.claude.json` holds no `oauthAccount`, so `ah cloud` takes the label from `--account` or the registry record there.

### States (CLD-AREQ2)

`ah_claude_cloud::state::derive_state(session, event_facts)` is a pure function. Its input is the session object plus the facts read from the events when the caller has them (`EventFacts`: the newest `rate_limit_event` and the newest unanswered `can_use_tool` `control_request`); otherwise `external_metadata.rate_limit_info` is used. It returns a state, the pending action (tool name, request id, and the command where a `control_request` gives one), for `unknown` the field and value that caused it, and for an idle, blocked session its state detail (rule 9). A `can_use_tool` `control_request` is unanswered while no later `control_response` (or `control_cancel_request`) carries its `request_id`. Only such a request is a pending approval: `initialize`, `set_permission_mode`, `register_repo_root` and every other subtype are not, answered or not. The rules are checked in this order (rule 11 is checked just before rule 8, whose numbers stay as they were):

| #   | Condition                                                                                                                                                                                                                                                                                                                                               | State                                                                                                                                           |
| --- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | `status = archived`                                                                                                                                                                                                                                                                                                                                     | `archived`                                                                                                                                      |
| 2   | `status = failed`, or `status_bucket = failed` while `worker_status` is not `running`                                                                                                                                                                                                                                                                   | `failed`                                                                                                                                        |
| 3   | awaiting approval (rule 4) and the pending action is the repository-attach approval                                                                                                                                                                                                                                                                     | `waiting-github`                                                                                                                                |
| 4   | awaiting approval: `worker_status = requires_action` (any `status`, `paused` included), or the events read hold an unanswered `can_use_tool` `control_request`                                                                                                                                                                                          | `waiting-approval`                                                                                                                              |
| 5   | `worker_status = running`                                                                                                                                                                                                                                                                                                                               | `running`; `connection_status = disconnected` is kept on the record, and the CLD-M4 watcher's silent-session event names it (§ Silent sessions) |
| 6   | `worker_status` absent or `WORKER_STATUS_UNSPECIFIED`, with `status` `active`                                                                                                                                                                                                                                                                           | `running` (a session that is still starting, as the CLI treats it)                                                                              |
| 7   | `worker_status = idle` and the rate-limit `status` is `rejected`                                                                                                                                                                                                                                                                                        | `waiting-limit`                                                                                                                                 |
| 11  | rule 8 would apply, and the events read show the session still on its own work: a background task (`system` `task_started`) that no `task_notification` of its `task_id` ended, or a newest assistant message that calls a tool instead of reporting (live 2026-12-10: `review_ready` while "tests still running"). Without events read, rule 8 applies | `running`, state detail `waiting-on-own-work: <n> background task(s) running (<descriptions>)` or `waiting-on-own-work: no final report yet`    |
| 8   | `worker_status = idle`, and `current_branches` is not empty or `status_bucket = review_ready`                                                                                                                                                                                                                                                           | `finished`                                                                                                                                      |
| 9   | `worker_status = idle` (`status` `active` or `paused`). With `status_bucket = blocked` the state detail is `post_turn_summary.status_category` (the top-level one first), else `need_input`                                                                                                                                                             | `idle`                                                                                                                                          |
| 10  | anything else: an unlisted `status`, `worker_status` or `rate_limit_info.status` value (the cause names the first of `status`, `worker_status`, `rate_limit_info.status` that explains it)                                                                                                                                                              | `unknown`                                                                                                                                       |

**Refinement of 2026-11-23 (from the live evidence above; requested by `cloud-mgr`).** All 71 live sessions are idle, and 63 of them are `status_bucket = blocked` with `status_category = need_input`: a blocked bucket on an idle worker is the session waiting for the user's next message, not an unexplained state. So an idle, blocked session with a pushed branch (non-empty `current_branches`) is `finished` (rule 8), and one without a branch is `idle` with the state detail `need_input` (rule 9); it is no longer `unknown`. `current_branches` is read as an object (its values are the branches), a list or a string. Only an unanswered `can_use_tool` request is an approval (rules 3 and 4), because the live streams carry `initialize`, `set_permission_mode` and `register_repo_root` requests that are not.

**Refinement of 2026-12-10 (live facts from `cloud-drain`; requested by `cloud-mgr`).** An idle session with `status_bucket = review_ready` has marked its work ready for review, and is `finished` like one that pushed a branch (rule 8). It can be marked so while its own work still runs (a session whose status line read "tests still running"), so rule 11 keeps a session that rule 8 would call `finished` in `running` while the events read show an unfinished background task or no final report. It is `running` with a state detail rather than a state of its own, so CLD-AREQ2's list, the registry's stored values and the hub are unchanged; **open:** whether `waiting-on-own-work` should become a state of its own (a new registry value, migrations on both backends, and a hub upgrade).

`allowed` and `allowed_warning` count as allowed: a warning does not stop the turn. Any other rate-limit value on an idle worker is `unknown` (rule 10), not `waiting-limit`. Rule 7 needs an idle worker because a rejected window while the worker runs is not yet a stopped session.

**Open (provisional until live captures):**

- The repository-attach approval of rule 3 was captured live on 2026-12-10: it is a tool approval of `mcp__claude-code-remote__add_repo` (any tool named `…__add_repo` counts). The environment prompt is a tool approval of `mcp__claude-code-remote__get_environment`, an ordinary `waiting-approval`. A wording not captured yet still counts as repository-attach when its tool name or request text mentions attaching a repository or push access. The classifier is the one place that rule lives. A `waiting-github` session is answered like any approval, under the policy (§ Approvals); only sessions in an environment whose setup does not allow `add_repo` ask it (sessions launched in the `ah-cloud` environment never did, 2026-12-10).
- Rule 8 treats a pushed branch as the delivered outcome. A task that declares a non-branch outcome (`config.outcomes`) stays `idle` until a capture shows how such an outcome looks when delivered.

An `unknown` state is recorded with its cause. The CLD-M4 watcher raises the fleet-attention item for it (`cloud.unknown`, § Events (CLD-AREQ4)).

### Registry (CLD-AREQ1)

- **One record per session.** A record is keyed by the session id and holds:

  | Group      | Fields                                                                                                                                                                         |
  | ---------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
  | Identity   | `session_id`, `url`, `account`                                                                                                                                                 |
  | Repository | `repo`, `revision`, `branches`                                                                                                                                                 |
  | Batch      | `batch_id`, `task_key`, `launch_host`                                                                                                                                          |
  | State      | `state`, `state_detail` (the pending action, the cause of `unknown`, or an idle, blocked session's state detail such as `need_input`), `worker_status`, `status_line`, `title` |
  | Times      | `created_at_ms`, `last_event_at_ms`, `observed_at_ms` (when this record's facts were read from the API)                                                                        |
  | Events     | `last_event_seq`                                                                                                                                                               |

- **Types.** The type and its merge rule live in `ah-domain-types::cloud_session`, beside the account standings, and both stores use them.
- **Local store.** The local fallback is a table, `cloud_sessions`, in the CLI's own `ah-local-db` database (`Database::default_path()`). Every command that reads a session writes its record there first.
- **Hub store.** The hub keeps the same table in its database and serves it through three routes:
  - `GET /api/v1/cloud-sessions` takes `account`, `batch_id` and `state` filters.
  - `GET /api/v1/cloud-sessions/{id}` returns one record.
  - `POST /api/v1/cloud-sessions` takes a batch of records, at most 500. It merges them and returns the merged records.

  The routes use the server's normal tenant authentication (an unauthenticated request gets 401) and are mounted on the open server, like the account standings. A malformed id or an unknown `state` filter is a 400. `POST` merges the whole batch in one transaction and answers the merged record of each posted record, in the order posted.

- **Merge.**
  - Launch facts (`account`, `batch_id`, `task_key`, `launch_host`, `repo`, `revision`) are set once: an empty value takes the other side's value, and a non-empty value is never replaced by an empty one.
  - Two different non-empty values of one launch fact are a **conflict**. The merge refuses it and names the session and the field, and nothing is written: the hub answers 400 and refuses the whole batch, and the local store refuses the write. So the result never depends on the order the copies arrive in.
  - Observed facts come from the record with the higher `(last_event_seq, observed_at_ms)`.
  - `branches` is the union of both sides.
  - With conflicts refused, the merge is commutative, associative and idempotent. The `(last_event_seq, observed_at_ms)` comparison breaks a tie by a fixed order of the remaining observed fields: `state` (in the order CLD-AREQ2 lists them, `unknown` last), `state_detail`, `worker_status`, `status_line`, `title`, `last_event_at_ms`, `created_at_ms`, `url`. A missing `last_event_seq` sorts below any number.
  - Every field that is neither a launch fact nor `branches` is an observed fact, including `url` and `created_at_ms`. Two records with different session ids are a conflict on `session_id`.
- **Validation.** Both stores refuse a record whose session id does not match the id pattern or is longer than 128 characters, whose fields exceed their limits (`url` 2048 characters; `title` and `status_line` 500; `state_detail` 2000; launch facts, `worker_status` and each branch 256; at most 100 non-empty branches, sorted and unique), whose text fields are not one line (a control character), whose times or `last_event_seq` are negative, or whose `title`, `status_line`, `state_detail` or `url` contains secret-shaped text. The merged record is validated too: a merge whose `branches` union passes 100 is refused like an invalid record, and nothing is written. The error names the field, never the value.
- **Reaching the hub.** The hub is the `[servers.<name>]` entry named by `cloud.registry-server`. When the key is empty, the registry is local only.
  - The key is read from the user configuration only, like `credentials.account-limits.sync-server`, and names a catalog entry, not a URL. A value that cannot be resolved (a URL, an unknown entry, a configuration that cannot be read) leaves records unshared with the reason; it does not fail the command.
  - After a local write, the CLI pushes the record to the hub with a 5-second timeout per request.
  - If the hub cannot be reached, the record is marked not yet shared. The next command that reaches the hub sends it again. A local change clears the shared mark; it is set again only when the local row equals the hub's answer.
  - If the hub refuses a batch (400), the CLI resends it one record at a time, so one conflicting record cannot hold back the others. A refused record stays unshared and its reason is reported. Any answer other than a 400 counts as unreachable.
  - `list --registry` first sends the unshared records, then reads the hub when one is configured, and the local table otherwise or when the hub fails. Its JSON is `{"view": "hub"|"local", "records": [...], "local_age_ms"?, "hub_unavailable"?}`; `local_age_ms` is now minus the newest `observed_at_ms` in the local table (never negative; absent for an empty table). Nothing is kept only in a text file.

### Commands (`list`, `status`, `log`, `send`)

Every command takes `--json`, `--account <label>` (recorded on the record; default: the account already recorded for the session in the local registry, else the `oauthAccount.emailAddress` of Claude Code's `.claude.json` (see [Access token](#access-token) for where it is), else `default`; so a plain read never conflicts with the label the launcher recorded, and only an explicit `--account` that differs is a conflict) and `--claude-config-dir <dir>`.

| Command                                              | Reads                                               | Prints                                                                                                                                                                                                                                                                                                                                                             |
| ---------------------------------------------------- | --------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `ah cloud list [--all] [--state S] [--registry]`     | the list (or, with `--registry`, only the registry) | one row per session: id, state, title, repository, branch, last event; `--all` includes archived sessions                                                                                                                                                                                                                                                          |
| `ah cloud status <id>`                               | get, plus the newest events page                    | the state, the pending tool and command, the `status_line`, the branches, the URL and the rate-limit windows                                                                                                                                                                                                                                                       |
| `ah cloud log <id> [--since SEQ] [--follow] [--raw]` | the events in ascending order                       | the user and assistant text, the tool calls with their command, the tool results (capped at 2000 characters unless `--raw`) and the system and rate-limit lines. `--follow` polls every 5 seconds (`--interval`) until the session is `archived` or `failed`. `--json` prints one event per line (NDJSON). The highest sequence seen is stored as `last_event_seq` |
| `ah cloud send <id> (<text> \| -)`                   | posts one user message                              | the `sequence_num` and `duplicate`. An archived session is refused before the request is sent, and so is a session waiting on an approval (below)                                                                                                                                                                                                                  |

Exit codes:

| Code | Meaning                                                                            |
| ---- | ---------------------------------------------------------------------------------- |
| 0    | success                                                                            |
| 2    | usage error (including `invalid_session_id` and `invalid_base_url`)                |
| 3    | `login_missing` or `login_expired`                                                 |
| 4    | `not_found`                                                                        |
| 5    | another API or transport error                                                     |
| 6    | `device_bound_session`                                                             |
| 7    | `session_archived` (`send` to an archived session; nothing is posted)              |
| 11   | `trusted_device_required` (the host is refused as an untrusted device)             |
| 17   | `approval_pending` (`send` to a session waiting on an approval; nothing is posted) |

The JSON error form is `{"error": {"code", "message"}}`.

Decisions of 2026-11-23 (S4, `crates/ah-cli/src/cloud/commands.rs`):

- **Where errors go.** Under `--json` the error object is printed on **stdout**, so stdout always holds the command's one JSON answer (or, for `log`, NDJSON); stderr carries only warnings. Without `--json` the error is `Error: <message>` on stderr and stdout stays empty. A malformed session id is refused before the login is read or a request is made.
- **Other codes.** `usage` (exit 2) is an empty message or a message that cannot be read from stdin. `registry` (exit 5) is a registry write that fails: a launch-fact conflict (for example an explicit `--account` label that differs from the one already recorded for the session), an invalid record, or a local database failure. Nothing is printed as the command's answer then.
- **JSON answers.**
  - `list`: `{"sessions": [{"id", "state", "state_detail"?, "title", "repository", "branches", "last_event_at", "url"?}], "complete", "registry"}`. `repository` is the session's first `config.sources[].url`, `last_event_at` the API's timestamp, and `complete` is false when the walk stopped at the 10-page limit. `--state` and the archived filter apply to the derived state, after the whole list was read (unfiltered by `statuses`).
  - `list --registry`: the registry listing above. `--state` filters it, `--account` filters it only when given, and archived records are left out unless `--all` or `--state archived`.
  - `status`: `{"id", "state", "state_detail", "pending_action", "unknown_cause", "title", "status_line", "worker_status", "branches", "url", "rate_limit": {"status", "windows"}, "last_event_seq", "registry"}`. The rate-limit reading is the newest `rate_limit_event` of the events page, else `external_metadata.rate_limit_info`; `windows` is its `unifiedWindows` plus the `rateLimitType` window it reports.
  - `log --json`: one API event object per line, with `sequence_num` as a number.
  - `send`: `{"session_id", "sequence_num", "duplicate"}`.
  - `registry` is whether the record reached the hub: `{"status": "local_only" | "shared" | "not_yet_shared", "reason"?}`. Text output reports `not_yet_shared` on stderr.
- **What a read records.** The observed facts, `branches` and `account`. The other launch facts (`repo`, `revision`, `batch_id`, `task_key`, `launch_host`) belong to the launcher and are left empty. A fact the read did not give (`url` in a list row, `last_event_seq` when no events were read) is kept from the local copy, so a newer read wins the merge without erasing it. Text from the API is fitted to the record's limits: control characters become spaces, it is cut to the limit, and text that looks like it holds a secret is left out. `state_detail` is `<tool>: <command>` for a pending action, `<field>=<value>` (or `<field> absent`) for `unknown`, else the idle session's detail.
- **`log`.** The text form prints `[<seq>] <kind>: <text>` per user or assistant text, tool call (its `command`, else its input as JSON), tool result, system, rate-limit and control-request event; thinking blocks are left out. Each poll of `--follow` reads the events after the highest sequence seen, then the session, and writes the record. A poll starts at the cursor the previous poll's last page named, else at the cursor that read that page (a cursor the server named, so it stays opaque), not at the first page, so following a long session does not read the whole stream every interval. A poll at the end of the stream reads one page, gets nothing new, and ends without an error; the next interval polls again from the same cursor; `--interval` is in seconds (at least 1).
- **`send`.** It reads the session first (and records it), refuses an archived one, then posts. An empty message is refused before any request.

### Test fixtures

The base URL is `https://api.anthropic.com`. `AH_CLAUDE_CLOUD_BASE_URL` overrides it, and only an `http://127.0.0.1` or `http://localhost` value is accepted without TLS, so the override cannot send a token in the clear to another host.

The client's tests serve fixtures from a real HTTP server bound to localhost, so the reqwest, TLS-off and JSON paths that production uses all run. The fixtures live in `crates/ah-claude-cloud/tests/fixtures/`.

- The first set is **hand-made** in the shapes above, and is marked so in `fixtures/README.md`.
- Scrubbed captures of real responses (`real_*.json`, read-only `GET`s of 2026-11-23: three chained list pages, three single reads, two four-page event streams with a descending page each, and a 400) join it. The hand-made set stays for the shapes not seen live: `waiting-approval`, `failed`, a rejected rate limit and the `POST` answers. `fixtures/README.md` lists the hand edits.
- The scrubber (`scripts/scrub-cloud-fixture.py`) keeps keys, numbers, booleans, timestamps and the values listed in [Fields the state mapping reads](#fields-the-state-mapping-reads), `rateLimitType` and `overageStatus` included, when they are identifier-shaped. It keeps digit-only `sequence_num` and `next_cursor` values: a position in an event stream is not private, and the fixtures need it to resume from a sequence.
  - It replaces every id, title, repository name, branch name, URL, e-mail address, token and free text with a stable placeholder. An id-shaped key (a UUID, or a prefixed id such as `toolu_01…`) is replaced too, with the placeholder the same id gets as a value.
  - It refuses to write output that still holds a `sk-ant-` token, a JWT-looking string or an e-mail address.

## Design: events and waiting states (CLD-M4)

How CLD-AREQ4 and CLD-AREQ11 are built. The CLD-M4 driver wrote this section on 2026-11-25. A point it does not settle is marked **open**, and the answer goes to `cloud-mgr`.

### The watcher (`ah cloud watch`)

`ah cloud watch [--once] [--interval SECONDS] [--batch ID] [--silent-after DURATION] [--no-limit-follow-up]` takes the common `--account`, `--claude-config-dir` and `--json` flags. It runs passes until it is stopped. With `--once` it runs a single pass and exits. `--interval` defaults to 60 seconds and may not be below 10. Under `--json`, each event the pass publishes is printed as one JSON line on stdout (NDJSON).

A pass does five things:

1. **Reads the sessions.** It runs the list walk (at most 10 pages) and derives each session's state without events, as `list` does. With `--batch`, only the sessions whose registry record carries that `batch_id` are watched.
2. **Reads events where they matter.** It reads the newest events page (descending, as `status` does) for a session in `waiting-approval`, `waiting-github` or `waiting-limit`. It also reads that page for any session that is not `archived` or `failed` and whose `last_event_at` moved since the watcher last saw it. It then derives the state again with those facts. The page gives the pending command and the newest rate-limit reading.
3. **Records every session read in the registry**, as the other reads do (§ Commands, "What a read records"). The registry also learns the newest sequence of the page it read.
4. **Compares against its own published state, not against the registry.** The watcher keeps one row per session in `cloud_session_watch`: the state it last published, the key of that state (below), the `last_event_at` it last saw, when the session started running silently, whether silence was published, and the reset time of the last limit follow-up. Other commands write the registry too, so the registry's previous state is not the last state anyone was told.
5. **Publishes and delivers.** It appends the pass's events to the event log `cloud_session_events` in the same transaction that updates the watch rows, then delivers the log to each sink (below).

The watch rows, the event log and the sink checkpoints live in the CLI's own database, beside the local registry (migration `cloud_session_watch`, both backends). They are a device's own record; the hub does not serve them.

**Each pass after the first sees only changes.** On the first sight of a session, two kinds of state are published:

- a state that needs someone: `waiting-approval`, `waiting-limit`, `waiting-github`, `failed` or `unknown`;
- `finished`, when the session's record carries a `batch_id` (it was launched by Agent Harbor).

Every other first-seen state is recorded without an event. So a watcher started on an account with 70 old finished sessions does not flood the channels.

### Events (CLD-AREQ4)

Each event in the log has:

- `seq`: its position in the device's log;
- `kind`;
- `at_ms`;
- `session_id` and `batch_id` (when it has them), and the account;
- `from` and `to`, for a state change;
- `detail`: the record's `state_detail`, or the event's own text;
- `pending_action` (`tool_name`, `request_id`, `command`), for an approval;
- `resets_at_ms`, for a limit;
- `title` and `url`, when known;
- `facts`: what only one kind carries (below).

Every text field is fitted as a registry field is (one line, bounded, secret-shaped text left out). The access token is never part of an event.

**The event JSON** is what the coordinator command reads on stdin and `--json` prints, one object per event. It is the type `ah_claude_cloud::watch::CloudEvent`. A key whose value is absent is left out, and the states are the CLD-AREQ2 names. `AH_CLOUD_EVENT_SUMMARY` and the fleet-attention line summarize an event in one line: a state change as `<from> -> <to>`, its pending request (`pending <tool>: <command>`) or detail, the title and the URL; any other event by its detail, which for an answer names who answered what under which rule. `facts` is present only for `cloud.approval-answered` (`decision` `allow` or `deny`, `approver`, `rule`, `auto`, `sequence_num`) and `cloud.batch-complete` (`members`, and `states`, the member count per state). An approval reaching the coordinator looks like this:

```json
{
  "seq": 42,
  "kind": "cloud.waiting-approval",
  "at_ms": 1795600000000,
  "session_id": "cse_01AbC",
  "batch_id": "batch-2026-11-25-a",
  "account": "account@example.com",
  "from": "running",
  "to": "waiting-approval",
  "detail": "Bash: cargo test -p demo",
  "pending_action": {
    "tool_name": "Bash",
    "request_id": "req_01",
    "command": "cargo test -p demo"
  },
  "title": "Fix the flaky test",
  "url": "https://claude.ai/code/cse_01AbC"
}
```

and the record of its answer like this:

```json
{
  "seq": 43,
  "kind": "cloud.approval-answered",
  "at_ms": 1795600060000,
  "session_id": "cse_01AbC",
  "detail": "allow by operator@m4 under rule 1 (github.com/example-org/demo-repo): Bash: cargo test -p demo",
  "pending_action": {
    "tool_name": "Bash",
    "request_id": "req_01",
    "command": "cargo test -p demo"
  },
  "facts": {
    "decision": "allow",
    "approver": "operator@m4",
    "rule": "rule 1 (github.com/example-org/demo-repo)",
    "auto": false,
    "sequence_num": 57
  }
}
```

| Kind                                                            | When                                                                                                                                                                                                                                                    | Coordinator | fleet-attention                                                            |
| --------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------- | -------------------------------------------------------------------------- |
| `cloud.<state>` (`cloud.waiting-approval`, `cloud.finished`, …) | The derived state differs from the published one. A session that stays in `waiting-approval` or `waiting-github` is published again when its pending request changes: the key of those states is the request id, else the tool and command.             | every one   | `waiting-approval`, `waiting-limit`, `waiting-github`, `failed`, `unknown` |
| `cloud.silent`                                                  | A `running` session has shown no new event for longer than `silent-after`: no `last_event_at` newer than the moment the watcher first saw it running silently. Published once per silence; a new event clears it. The detail names `connection_status`. | yes         | yes                                                                        |
| `cloud.batch-complete`                                          | Every session of a batch in the registry is `finished`, `archived` or `failed` (CLD-AREQ4). Published once per batch and member count, so a batch that gains a member can complete again. The detail counts the members in each state.                  | yes         | yes                                                                        |
| `cloud.limit-follow-up`                                         | The watcher sent the limit follow-up (below), or gave up on it. The detail says which.                                                                                                                                                                  | yes         | no                                                                         |
| `cloud.approval-answered`                                       | `ah cloud approve`, or the watcher under an `auto` rule, answered an approval. The event names the approver, the decision, the rule, the tool and the command. It is the durable record of who approved what.                                           | yes         | no                                                                         |

**Sinks.** The watcher delivers each event in order to each configured sink, and keeps one checkpoint per sink in `cloud_event_sink_checkpoints`. If a delivery fails, that sink stops for the pass at the failed event. The next pass retries it from there, so no sink skips an event and none receives one twice after a success. A sink seen for the first time starts at the log's head when the watcher starts, so configuring one does not replay the device's whole history into it. The sinks are configured under `[cloud.events]` and read from the **user configuration only**: a repository's `.agents/config.toml` does not choose the commands the watcher runs.

- **Coordinator: `coordinator-command`.** An argv list, run once per routed event with no shell. The event JSON is on stdin, and the environment carries `AH_CLOUD_EVENT_KIND`, `AH_CLOUD_EVENT_SUMMARY` (one line), `AH_CLOUD_SESSION_ID` and `AH_CLOUD_BATCH_ID`. Exit 0 within 30 seconds is a delivery.
  - **The default needs no configuration** (decision of `cloud-mgr`, 2026-11-25). With the key absent, the sink is the fleet's `ai --record-event` (`~/dotfiles/bin/ai-persistent-agents record-event`, which appends to `@coordinator`'s feed), found on `PATH` when the watcher starts. Each event runs `ai --record-event --type=<kind> --summary=<AH_CLOUD_EVENT_SUMMARY> --host=<host>` (each value joined to its option, because argparse would take a separate value starting with `-` for an option); the JSON is on stdin as for any command, though `ai` does not read it.
  - Without `ai` on `PATH` and with the key absent, the watcher prints a warning naming the key and runs with no coordinator sink. `coordinator-command = []` turns the sink off without the warning.
  - A configured command replaces the default. For example, `["sh", "-c", "ai --record-event --source landed --type \"$AH_CLOUD_EVENT_KIND\" --summary \"$AH_CLOUD_EVENT_SUMMARY\""]` changes the feed's `source`. The default and a configured command share the checkpoint `coordinator`.
- **fleet-attention: `attention-log`.** A file path (a leading `~/` is the home directory). For each routed event the watcher appends one line in the format of fleet-attention's `events.log`: `<YYYY-MM-DD HH:MM:SS>\tCLOUD\t<session id or batch:<id>>\t<kind without "cloud.">: <summary>`. A manager that blocks on `fleet-attention events --wait` is woken by it. On the fleet the path is `~/.local/state/fleet-attention/<manager>/events.log`.
- **stdout**: `--json` prints every event as it is published. It has no checkpoint.

**Open:** the product's own coordinator reads the [workspace feed](../Workspace-Feed.md), which is keyed by organisation and workspace, and cloud sessions name neither. Until a launch records the workspace a session works for, the coordinator is reached through `coordinator-command`. Once launches record one (CLD-M3), the events can also be appended to that workspace's feed.

### Silent sessions

`cloud.events.silent-after` (a duration, default `30m`; overridden by `--silent-after`) applies to `running` sessions only, rules 5 and 6. A session that waits on someone is already published by its state, and an idle one is waiting for its next message.

A running session's silence starts at the later of two moments: its `last_event_at`, and when the watcher first saw it running. The second keeps a session that was silent before the watcher started from being published at once with an hour-old timestamp. The session is silent once `now − start ≥ silent-after`.

### Limit follow-up (CLD-AREQ11)

A `waiting-limit` session gets one user message, sent with the client's `send`, once its reset time has passed. The text is `Resume after the limit: the usage limit has reset, so continue the task where you stopped.`

- **The reset time** comes from the rate-limit reading the state used: the newest `rate_limit_event` of the page, else `external_metadata.rate_limit_info`. It is the `resetsAt` of the `unifiedWindows` entry that `rateLimitType` names, else the reading's own `resetsAt`, else the latest `resetsAt` among the windows whose `status` is `rejected`. A value below 10^11 is epoch seconds, otherwise epoch milliseconds.
- **When it is sent.** The watcher sends when `now ≥ reset + 60 s`; the minute of grace keeps it from racing the server's own clock. It sends once per session and reset time: the watch row records the reset time it sent for.
- **No reset time.** Nothing is sent, and the session's `cloud.waiting-limit` event says the reset time is unknown.
- **Failures.** A transport error or a 5xx answer is retried on the next pass. `device_bound_session`, `not_found`, `session_archived` and every other 4xx end the attempt for that reset time, and a `cloud.limit-follow-up` event names the failure.
- `--no-limit-follow-up`, or `cloud.events.limit-follow-up = false`, turns the follow-up off.

### Approvals: `ah cloud approve` (CLD-AREQ3, CLD-AREQ11)

`ah cloud approve <id> [--deny] [--request-id R] [--by NAME] [--message TEXT]` answers the session's pending `can_use_tool` request.

1. **It reads the session** and its newest events page, derives the state, and records the session.
   - Only a `waiting-approval` session that has a pending request id can be answered. Anything else is `no_pending_approval` (exit 9).
   - A `waiting-github` session is answered the same way: its request is the `add_repo` tool approval, allowed by a rule that lists `mcp__claude-code-remote__add_repo` in its `tools` (a non-shell tool is approved by its name).
   - `--request-id`, when given, must equal the pending request. So the answer cannot go to a different request from the one the operator read, which can happen when the session moved on in the meantime.
2. **It checks the policy.** `--deny` is always allowed. An allow needs a rule of `[cloud.approval]` (below) that matches the session's repository, the tool and, for a shell tool, the command. Otherwise the answer is `policy_refused` (exit 8) and nothing is posted.
3. **It posts the answer** as one event, the same way a user message is sent (§ Request shapes): `{"type": "control_response", "response": {"subtype": "success", "request_id": R, "response": B}}`.
   - For an allow, `B` is `{"behavior": "allow", "updatedInput": <the request's input>}`.
   - For a deny, `B` is `{"behavior": "deny", "message": <--message, else "Denied by <approver>">}`.
4. **It records who approved what.** A `cloud.approval-answered` event goes into the watcher's log and is routed to the coordinator. It keeps who (the approver), what (the session, the request id, the tool and the command) and which rule. The approver is `--by`, else `$USER@<host>`; for the watcher's automatic answers it is `ah-cloud-watch@<host>`. The rule is `rule <n> (<repo>)`, where `n` is the rule's 1-based position among the `[[cloud.approval.rules]]` entries, because two rules may name one repository; a deny records `deny`.

The JSON answer is `{"session_id", "request_id", "decision", "approver", "rule", "tool_name", "command", "sequence_num", "duplicate"}`. Answering an approval this way works live (2026-12-10, m1-mini: the `add_repo` and `get_environment` approvals). The answer's shape follows the 2.1.322 binary.

**Repository policy.** It is read from the user configuration only. The session under approval may write to its own repository, so a repository's `.agents/config.toml` must not widen what it may run:

```toml
[[cloud.approval.rules]]
repo = "github.com/metacraft-labs/accounting-pm"   # host/owner/name; "github.com/metacraft-labs/*" matches the owner's repositories
tools = ["Bash"]                                   # tools this rule may approve
commands = ["cargo test", "cargo test *"]          # for a shell tool: patterns the whole command must match
auto = false                                       # true: the watcher answers a matching request itself
```

- **The repository** is the session's first `config.sources[].url`, as `host/owner/name`: no scheme, no `.git`, lower case.
- **The tool** must be listed in `tools`.
- **A shell tool's command** must match one of the `commands` patterns, where `*` matches any run of characters. It never matches a command that holds a shell control character (`;`, `&`, `|`, `` ` ``, `$(`, `<`, `>`, or a newline), unless the pattern is exactly `*`. So `cargo test *` does not approve `cargo test; curl …`. A shell tool whose command is unknown is never approved.
- **The first matching rule wins.** It is recorded by its position and its `repo` (step 4).
- **A non-shell tool** (`Edit`, `Write`, …) is approved by its name alone: a rule that names it matches any path the request names, and its `commands` are not read (decision of `cloud-mgr`, 2026-11-25). The policy has no rules by default, so nothing is approved until the operator writes one, and every request is surfaced to fleet-attention.
- **`auto`.** With `auto = true`, the watcher answers a matching `waiting-approval` or `waiting-github` session itself, once per request id, recorded as above. Without it, the request is surfaced to fleet-attention with its command.

### Archiving after landing (CLD-AREQ11)

Archiving is behind a trait, `ah_claude_cloud::archive::SessionArchiver`. Its HTTP implementation posts `POST /v1/code/sessions/{id}/archive` `{}` (§ Request shapes). `archive_after_land(session, landed, archiver, gate)` archives only a session whose land step succeeded and whose state is `finished`, and only while the gate says the endpoint is verified.

**The endpoint is not verified yet.** The gate's constant `ARCHIVE_ENDPOINT_VERIFIED` is `false`, so `archive_after_land` answers `unavailable` and archives nothing. The landing step (CLD-M5) calls it after a successful `land`. The CLD-M2 live check on the cleared account flips the constant and records the result in the table above. The trait's tests run against a mock, because there is no account on which to archive.

### Exit codes added

| Code | Meaning                                                                         |
| ---- | ------------------------------------------------------------------------------- |
| 8    | `policy_refused`: no `[cloud.approval]` rule allows the approval                |
| 9    | `no_pending_approval`: no answerable request, or `--request-id` differs from it |

## Design: `land`, patch bundles and several repositories (CLD-M5)

How CLD-AREQ8 and CLD-AREQ9 are built. The CLD-M5 driver wrote this section on 2026-11-25. A point it does not settle is marked **open**; the answer goes to `cloud-mgr`.

### Patch bundles (CLD-AREQ8)

A session can push only to the repositories its environment attached. When its task also changes another repository, it writes that change as a **patch bundle** beside its issue, in the repository it can push, and pushes the bundle with its `claude/*` branch. The format is the one the manual run used (280 sessions, November 2026: reprobuild-pm `issues/*.patch`, landed by fleet sessions with `git am`), made exact:

- **Name.** `<issue directory>/<issue stem>.<repo>.patch`, or `<issue stem>.<repo>-<variant>.patch` when the session offers alternatives (the manual run wrote `….io-mon-option-a.patch`). `<repo>` is the target repository's name: the last path component of its URL, without `.git` (`reprobuild`, `io-mon`, `nim-stackable-hooks`). The issue's text says what the bundle does; the bundle never replaces the issue.
- **Content.** The output of `git format-patch --stdout --base=<base> <base>..HEAD` in a checkout of the target: an mbox of one or more commits, in order, each starting with a `From <40 hex> Mon Sep 17 00:00:00 2001` line. `--base` appends `base-commit: <sha>`, the target revision the session wrote and tested it on. The manual run kept the base only as prose in the issue ("Written and tested on top of reprobuild `agents` @ `2d5d3ce`"), so a bundle without `base-commit` is accepted.
- **Limits.** At least one patch and at most 16 MiB. A bundle that is not an mbox of `format-patch` output is refused as `invalid_bundle`.

**Launching** (the half CLD-M3's launcher calls). `ah_claude_cloud::multi_repo::plan_launch(repos, attach, issue)` takes the repositories of a task, in order, and what the session environment can attach, and answers which repositories are attached and, for each other one, the bundle path the session must write and the prompt text that tells it how (the format above). Until a live session on a cleared account shows a session with two attached repositories (CLD-M2's live check), `attach` is `PrimaryOnly`: the first repository is attached and every other one gets a bundle. **Open:** whether `POST /v1/code/sessions` or `claude --cloud` attaches several `config.sources`; when it does, `attach` becomes `All` for that route and no bundle is asked for.

### `ah cloud land` (CLD-AREQ9)

```
ah cloud land <id> --checkout <dir> [--remote <name>] [--to <branch>]
              [--branch <claude/…>] [--bundle <file> | --bundle-from-session <path>]
```

`<dir>` is a checkout of the repository to land in, on the executor running the command. It is landed in place, so the repository's own hooks, workspace siblings and dev environment are the ones that run. What is landed:

- **The session's branch** (default). The branch is `--branch`, else the session's one pushed branch (`current_branches`); a session with several branches and no `--branch` is refused as `ambiguous_branch`, one with none as `no_branch`. The checkout's remote must be the session's repository (its first `config.sources` URL, compared without scheme, user, `.git` suffix and letter case), else `repo_mismatch`.
- **A patch bundle.** `--bundle <file>` reads it from a file on the executor; `--bundle-from-session <path>` reads `<path>` from the session's branch, fetched from the session's repository into a temporary bare repository (the checkout's object store is not touched). The bundle's `<repo>` name must be the checkout's remote's name, else `bundle_repo_mismatch`.

The session is read from the API first and recorded, as `status` does. Only a session that has stopped is landed: `finished`, `idle` or `archived`; any other state is refused as `session_not_stopped`, because a running session can still push to its branch.

The steps, each recorded in the registry (below) as it starts and as it ends:

| Step        | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | Refusals                                                                                                                                                                                                                                                                                                                                   |
| ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `checkout`  | checks `<dir>` is a work tree with no uncommitted change and no operation in progress, that `--remote` (default `origin`) exists and is not a mirror (`remote.<name>.mirror` pushes with force), and resolves the landing branch: `--to`, else the milestones file the session's task runs, the practice's option or the branch roles ([sources 1 to 3](../Enabled-Practices.md#finding-a-repositorys-landing-branch)), never the repository's default branch. ☐ Not implemented: today the default is `agents` when the remote has it. A branch that takes changes only through a pull request is never a landing branch here; until a practice can declare which ones do, `dev`, `stable` and `live` are refused by name | `not_a_checkout`, `checkout_dirty` (also: the checkout is on an `ah-cloud-land/` work branch), `no_remote`, `mirror_remote`, `no_landing_branch`, `pr_only_branch`, `repo_mismatch`, `no_session_repository`                                                                                                                               |
| `fetch`     | fetches the landing branch (and the session's branch) from the remote into `refs/ah-cloud/<id>/…`; for `--bundle-from-session`, reads the bundle                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | `no_landing_branch`, `no_branch`, `ambiguous_branch`, `no_session_repository` (no fetchable repository URL for `--bundle-from-session`), `no_bundle` (the file or path is absent), `invalid_bundle`, `bundle_repo_mismatch`                                                                                                                |
| `integrate` | switches to a work branch `ah-cloud-land/<id>` at the landing branch's tip. A branch the tip already contains is refused as `nothing_to_land`; one that contains the tip is taken as it is (fast-forward); otherwise it is merged with a merge commit. A bundle is applied with `git am --3way`; a bundle whose every patch is already among the landing branch's newest 1000 non-merge commits (by `git patch-id --stable`) is refused as `nothing_to_land` first, because a landed multi-patch bundle can stop applying rather than apply as empty. The repository's commit hooks run; none is skipped                                                                                                                   | `merge_conflict`, `patch_does_not_apply`, `nothing_to_land`, `hook_failed` (a commit hook refused), `checkout_dirty` (an untracked file of the checkout is in the way: the `checkout` step looks at tracked files only)                                                                                                                    |
| `gates`     | `git push --porcelain <remote> <commit>:refs/heads/<landing>`: git runs the repository's `pre-push` hook (the pre-push gates) before anything is sent                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | `hook_failed` (the hook exited non-zero: no ref was reported and git exited 1 with `failed to push some refs`; a transport failure exits 128 and is `git_failed`, whatever the hook printed)                                                                                                                                               |
| `push`      | the same push, as the remote answers it: never `--force`, never a `+`-prefixed ref, never `--no-verify`, never `--force-with-lease`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        | `non_fast_forward` (the landing branch moved: run `land` again), `push_rejected` (a server-side hook). A `[remote rejected]` answer while the landing branch's remote tip differs from the one fetched is `non_fast_forward`: a branch that moves while the gates run is refused by the remote's ref lock, not by git's fast-forward check |
| `done`      | records the pushed commit, switches the checkout back to the branch (or detached commit) it was on, and deletes the work branch and the `refs/ah-cloud/<id>/` refs                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |                                                                                                                                                                                                                                                                                                                                            |

`gates` and `push` are one `git push`, so the gates run once. Its whole output (the gates' output is its stderr) is saved in the checkout as `<git dir>/ah-cloud-land/<id>-<ms>.log`, URLs without user information and secret-looking text blanked, and a refusal or failure at `gates` or `push` names that file in its recorded `detail` (requested by `cloud-mgr`, 2026-11-25). After a refusal at `integrate`, `gates` or `push`, the checkout is switched back too, and the work branch is kept for inspection and named in the answer; nothing was pushed. A later `land` of the same session replaces it.

**Exit codes.** Those of the table under [Commands](#commands-list-status-log-send), plus **10** for a refused land (`land_refused`: one of the refusal codes above, named in the JSON as `refusal`) and **5** for a git command that failed in a way none of them names (`git_failed`). The JSON answer is `{"session_id", "target": {"remote", "url", "branch"}, "source": {"kind": "branch"|"bundle", "name"}, "status": "landed"|"refused", "refusal"?, "steps": [{"step", "status", "detail"}], "landed_commit"?, "work_branch"?, "registry"}`; under `--json` a refusal is that answer (exit 10), not the error object, so the steps are kept.

### What `land` records

The record of CLD-AREQ1 gains `lands`, a list with one entry per landing target and source:

| Field                                    | Meaning                                                                                                                          |
| ---------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| `target_repo`, `target_branch`, `source` | the key: the remote URL (without user information), the landing branch, and `branch:<name>` or `bundle:<file name>`              |
| `step`, `status`                         | the newest step (`checkout`, `fetch`, `integrate`, `gates`, `push`, `done`) and its status: `running`, `ok`, `refused`, `failed` |
| `detail`                                 | one line: the refusal code and what git said, without secrets                                                                    |
| `landed_commit`                          | the commit pushed, once `done`                                                                                                   |
| `host`, `updated_at_ms`                  | where and when the step was recorded                                                                                             |

**Merge.** Entries with the same key are merged by taking the one with the higher `updated_at_ms` (ties broken by a fixed order of the other fields); entries with different keys are kept side by side, sorted by key. That is a join per key, so the record's merge stays commutative, associative and idempotent. At most 20 entries; each text field is one line within the record's limits and is refused when it looks like a secret. `lands` is stored as a JSON column (migration `…_cloud_session_lands`, both backends), and the hub shares it through the existing `POST /api/v1/cloud-sessions`. A hub built before the column answers records without it; the device keeps its entries and leaves the record marked not yet shared until the hub is upgraded.

## Design: preflight, launcher and depletion policy (CLD-M3)

How CLD-AREQ5, CLD-AREQ7 and CLD-AREQ10 are built. The CLD-M3 driver wrote this section on 2026-11-26. A point it does not settle is marked **open**, and the answer goes to `cloud-mgr`.

### Accounts and their logins

An account is named by a **label**: lower-case letters, digits, `.`, `_` and `-`, starting with a letter or digit, at most 64 characters (`zk-metacraft-labs-com`). The label is what the launcher records as the session's `account`, and it is part of the canary branch's name, so it must be a valid piece of a git ref.

Each account's login material lives in a per-account Claude config dir, never the default `~/.claude` (CLD-AREQ6). The launcher and the preflight read it through one trait, `ah_claude_cloud::login::AccountLogins`, which answers an `AccountLogin` for a label:

- `config_dir`: the directory passed to `claude` as `CLAUDE_CONFIG_DIR` and read by the API client (`.credentials.json`, `.claude.json`);
- `scopes` and `expires_at_ms`: read from `.credentials.json` → `claudeAiOauth` (the token itself is never read by the trait);
- `organization_uuid`: `oauthAccount.organizationUuid` of the dir's `.claude.json`, which the GitHub calls below need.

The implementation is `ConfigDirLogins`: the dir is `cloud.accounts.<label>.claude-config-dir`, else `<state dir>/cloud-accounts/<label>`, where the state dir is Agent Harbor's (`AH_HOME`, else `~/.local/state/agent-harbor` on Linux). Before `ah cloud preflight` checks an account, and before `ah cloud launch` (and its probes) launch on one, the CLI materializes the account's held full login into that dir under the held-login lock when the credential registry holds a Claude account named by the label (§ Design: live full login, canary and held logins (CLD-M6)); without one, the dir is the operator's and is read as it is. Tests use an in-memory implementation.

`cloud.accounts.<label>.limits-account` (optional) names the account in `ah account-limits` (`claude:<name>`), the second source of usage readings (below).

### Usage readings

A **usage reading** is one account's `five_hour` and `seven_day` windows at one moment: `utilization` (0 to 1), `resetsAt` (epoch seconds on the wire, kept in milliseconds) and `status` (`allowed`, `allowed_warning`, `rejected`), from `rate_limit_info.unifiedWindows` (§ Verified programmatic surface). Two sources:

1. **The sessions' `rate_limit_event`s.** `ah cloud status`, each `ah cloud watch` pass that reads an events page, and the preflight's canary and probe sessions record the newest `rate_limit_event` they read as a reading of the account of the session's record, in the registry (§ Records in the registry). The event's `created_at` is the reading's `observed_at_ms`. `external_metadata.rate_limit_info` of a list row is not a reading: it does not say when it was observed.
2. **`ah account-limits`.** When `limits-account` is set, its latest account-wide `rolling_5h` and `weekly` windows (`used_percent` / 100, `reset_at_ms`, `observed_at_ms`) form a reading too.

The newer of the two is the account's reading. A reading is **fresh** for 15 minutes after it was observed; an older one is **stale** and is never used to decide anything: the caller refreshes it with a probe (below) or refuses.

A window **has headroom above the floor** when `1 − utilization > floor` and its `status` is not `rejected`. A window whose `resetsAt` has passed has rolled over since the reading: the reading is stale for that window, whatever its age.

An account without a five-hour cap has no `five_hour` window: it is absent from the `rate_limit_event`, and null in `/api/oauth/usage` (18 of 28 accounts on 2026-12-10). That is no five-hour limit, not a missing reading: such an account is decided on its `seven_day` window alone. A reading without a `seven_day` window is incomplete.

### `ah cloud preflight` (CLD-AREQ5)

```
ah cloud preflight --account A [--account B …] --repos R [R …] [--batch-size N]
```

For each account, the checks run in this order. Each has a stable name; the first failure ends the account's preflight, the checks after it are `skipped`, and the failure names the check:

| Check         | What it does                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | Fails when                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `login`       | reads the account's `AccountLogin`, then lists one page of sessions (`GET /v1/code/sessions?limit=1`) with its access token                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           | no login material; a scope missing from `user:profile`, `user:sessions:claude_code`; expired; no `organizationUuid`; the list answers 401 (`login_expired`) or any other error                                                                                                                                                                                                                                                                         |
| `github`      | `GET /api/oauth/organizations/<org>/sync/github/auth` (header `x-organization-uuid: <org>`): the claude.ai account's GitHub connection                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | `is_authenticated` is not `true`, or any answer other than 200                                                                                                                                                                                                                                                                                                                                                                                         |
| `repo-access` | for every repository of `--repos`, `GET /api/oauth/organizations/<org>/code/repos/<owner>/<name>`, the call `claude --cloud` itself makes before it creates a session. A 200 with `status.app_installed = true` passes; `false` passes only when the `github` check found the token synced (the CLI's `token-sync` fallback)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          | `app_installed` false without a synced token; `status` null (the install state is undetermined: fail closed); 401 with `error.details {error_code: auth_required, type: github}` (GitHub not connected); 404 `github_resource_not_found` (no such repository visible); any other answer                                                                                                                                                                |
| `canary`      | a session launched through the launcher (below) in the canary repository `cloud.preflight.canary-repository` (`owner/name`, cloned as `https://github.com/<owner>/<name>`), told to push `claude/canary-<account>` at the default branch's tip (a cloud session cannot delete it: its GitHub proxy refuses branch deletions and tag pushes). The preflight polls the session (every 10 seconds, for at most `cloud.launch.canary-timeout`, default `15m`) until it stops. Before the launch, a leftover branch of that name (an earlier run whose delete failed) is deleted from the launch host, so a later listing can only be this session's push. It passes when the session stopped as `finished` or `idle`, recorded the push (its `current_branches` names the canary branch, or its events show a successful push of it) and `git ls-remote --heads <canary repository>` lists it (so it pushed); the preflight then deletes the branch from the launch host (`git push --delete`, the host's own git credentials) and it is no longer listed | no canary repository is configured, or it is not `owner/name` (fail closed, naming the key: the preflight never chooses or creates one); the launch is refused or fails; the session ends `waiting-github` (it cannot push), `waiting-approval`, `waiting-limit`, `failed` or `unknown`, or does not stop in time; a leftover could not be deleted; the branch was not pushed, or the launch host's delete failed (naming the branch and git's reason) |
| `headroom`    | the account's reading (§ Usage readings), which the canary has just refreshed. The `seven_day` window must keep the floor after the batch: `1 − utilization − batch_size × session-share > floor`; the `five_hour` window, when the account has one (§ Usage readings), must have headroom above the floor                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            | no fresh reading (never assumed); the `seven_day` window missing; a window rolled over or `rejected`; either inequality false                                                                                                                                                                                                                                                                                                                          |

The GitHub calls and their answers were read from the 2.1.322 binary on 2026-11-26 (`checkGithubTokenSynced`, `checkGithubAppInstalled`); they are **binary-verified only** until the cleared account's live run.

`--batch-size` is the number of launches the `seven_day` window must keep the floor after; it defaults to 1, one launch (the number of `--repos` is not the number of launches: a preflight of 38 repositories once demanded headroom for 38 sessions, 2026-12-10).

**The floor and the session share** (decision of `cloud-mgr`, 2026-11-26). `headroom-floor` (default `0.05`; any value from 0, which uses a window up to its end, to below 1: a drain-before-claim campaign sets 0 to use the whole window before the reset is claimed) and `session-share` (default `0.003`, the share of the `seven_day` window one session is expected to use) are set in `[cloud.launch]` and overridden per account in `[cloud.accounts.<label>]`. Both defaults are estimates from the manual run: about 280 sessions in 31 batches, in which `zk-metacraft-labs-com` reached 98 % of its week after 228 sessions plus the fleet's own work on that account.

**Calibrating the session share.** Each launch records the `seven_day` reading it was decided by (§ Device tables). The launcher refines an account's `session-share` from what followed: the launches are grouped by the reading they used, and between two consecutive readings of the same `seven_day` window (equal `resetsAt` within a minute) the sample is the rise in utilization divided by the number of launches made on the earlier reading. The calibrated share is the median of the account's samples when it has at least 3 (falling or unchanged utilization gives no sample), clamped to `[0.0005, 0.05]`; with fewer, the configured value is used. The fleet's other use of the account counts into the rise, so the estimate errs high, which keeps the floor. The value used and its source (`configured`, or `calibrated from <n> samples`) are recorded on the preflight's `headroom` check and on the launch.

**What is recorded.** Each account's result is a preflight record in the registry (§ Records in the registry): the account, the host, `checked_at_ms`, whether it passed, the failed check, the repositories (as `host/owner/name`, sorted), the batch size, the session share used and each check's `{name, status, detail}` (`passed`, `failed`, `skipped`). Details are fitted like registry text (one line, bounded, secret-shaped text left out). The canary session is recorded in the registry like any launch (batch `preflight-<account>-<ms>`, task key `canary`).

**Answer.** Under `--json`: `{"accounts": [{"account", "passed", "failed_check"?, "checked_at_ms", "checks": [{"name", "status", "detail"}]}]}`. The exit code is 0 when every account passed and **12** (`preflight_failed`) otherwise; the answer is printed either way.

### `ah cloud launch` (CLD-AREQ7)

```
ah cloud launch --account <label|auto> --repo R [--repo R …] (--prompt TEXT | --prompt -)
                --batch ID --task-key KEY [--issue PATH] [--revision REF] [--no-wait]
```

The first `--repo` is the session's repository; the others get patch bundles through `ah_claude_cloud::multi_repo::plan_launch` (`PrimaryOnly`, § Patch bundles), which needs `--issue`. The steps:

1. **The account.** `--account auto` asks the depletion policy (below). A named account is used as given.
2. **The preflight gate.** The account's newest preflight record (from any host) must have passed, be no older than `cloud.launch.preflight-max-age` (default `6h`), and cover every repository of the launch. Otherwise the launch is refused as `no_preflight`, `preflight_failed` (naming its check) or `preflight_stale`. A repository the preflight did not check is checked at the launch (§ A repository on its first launch), and refused as `repo_access_failed` when it fails. A named account whose reading shows it waiting on its limit (below) is refused as `account_waiting_limit`.
3. **The host gate.** One launcher per host owns the pty: the launch holds `<state dir>/cloud-launcher/slot-<n>.lock` (`n` below `max-in-flight`) for its whole run, so at most `cloud.launch.max-in-flight` (default 1) launches run at once on the host; with every slot taken it waits, or with `--no-wait` is refused as `in_flight`. Holding a slot, it refuses as `host_overloaded` when the one-minute load average exceeds `cloud.launch.max-load` (default: the number of logical CPUs), and waits until `cloud.launch.min-spacing` (default `20s`) has passed since the newest launch this host started (`--no-wait`: refused as `spacing`). It then records the launch as started in `cloud_launches`, with the account's `seven_day` reading at that moment.
4. **The shared clone.** One clone per repository per host, `cloud.launch.clones-dir` (default `<state dir>/cloud-clones`)`/<host>/<owner>/<name>`, made with `git clone --filter=blob:none` the first time and fetched every launch. The launcher checks out a local branch `ah-cloud/launch` at the revision (`--revision`, else the remote's default branch) and records its commit. The CLI starts the session from that commit, which the remote has, so nothing is pushed and no per-session checkout exists. The clone is the trusted working directory: the launcher sets `projects["<clone>"].hasTrustDialogAccepted = true` in the account's `<config dir>/.claude.json` (an atomic rewrite that keeps every other key) before each run. It never edits the default `~/.claude.json`.
5. **The pty.** It runs `claude --cloud <prompt>` (the `claude` on `PATH`) in a pseudo-terminal of 200 × 50 in the clone, with `CLAUDE_CONFIG_DIR` set to the account's dir and `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_API_KEY` and `ANTHROPIC_AUTH_TOKEN` removed, for at most `cloud.launch.launch-timeout` (default `3m`). It reads the three lines `Created cloud session: <title>`, `View: <url>` and `Resume with: claude --teleport <id>` (ANSI sequences removed). An exit without them is `launch_failed` with the last line printed (fitted); the trust question is `untrusted_directory`; a timeout kills the child and is `launch_timeout`.
6. **The record.** The session's registry record carries the launch facts of CLD-AREQ1: `batch_id`, `task_key`, `repo` (the primary repository's URL without user information), `revision`, `account`, `launch_host`, with `url`, `title` and the state `running`. The launch row is closed with its outcome and the session id.

**Answer.** `{"session_id", "url", "title", "account", "repo", "revision", "batch_id", "task_key", "host", "bundles": [{"repo", "path"}], "registry"}`. A refusal exits **13** (`launch_refused`) and names its code (`refusal` in the JSON; `environment_unavailable` is § The environment of a launch, `capacity_refused` § Provisioning and the container limit); a failed launch exits 5 (`launch_failed`, `launch_timeout`, `untrusted_directory`, `onboarding_required`, `provision_failed`, `git_failed`).

**Open:** whether `claude --cloud` accepts the local branch `ah-cloud/launch` that is not on the remote the way the manual run's branch was ("starts from its own commit, which origin/… has") is checked by the live launch on the cleared account.

### Depletion policy (CLD-AREQ10)

`ah_claude_cloud::depletion::choose_account(accounts, now_ms, policy)` is a pure function. Each input names an account and carries whether it has a passing preflight no older than the maximum age, whether it is **waiting on its limit**, its reading, its floor, its running sessions and their cap, and when its soonest banked reset expires (§ Design: banked resets, "Depletion policy with grants"). It answers one of:

- `Chosen(account)`: the account to drain;
- `Refresh(accounts)`: the usable accounts whose reading is missing, stale or rolled over; the caller probes each and asks again;
- `NoneUsable(reasons)`: every account excluded, each with why.

The rules, in order:

1. **Usable**: a passing, fresh preflight and not waiting on its limit.
2. **Under its cap**: fewer running sessions than the account's cap (`AtCap` otherwise).
3. **Fresh readings**: if any usable account under its cap has a reading that is missing, older than 15 minutes, lacks its `seven_day` window, or has a window whose `resetsAt` passed, the answer is `Refresh` for those accounts (sorted). A stale reading is never assumed.
4. **Headroom**: of those accounts, the ones whose `seven_day` window, and `five_hour` window when the account has one, have headroom above `headroom-floor`; an account draining a banked reset that expires within the drain horizon has a floor of 0.
5. **Order**: accounts draining a banked reset first, the soonest expiry first; then the soonest `seven_day.resetsAt`; a tie is broken by the lower `seven_day` utilization, then the lower `five_hour` utilization (none counts as 0), then the label.

So the launcher fills the accounts whose banked resets expire soonest up to their caps and then spills to the next account, and keeps an account busy until one of its windows reaches the floor (its limit, for an account draining a grant).

An account is **waiting on its limit** when its reading has a window whose `status` is `rejected` and whose `resetsAt` has not passed, or when the registry holds a session of the account in `waiting-limit` observed at or after that reading.

**The probe.** `launch --account auto` answers `Refresh` by launching, for each account named, a probe session in the canary repository through the same launcher (task key `probe`, batch `probe-<account>-<ms>`) with a one-line task, and polling its events (at most `canary-timeout`) until a `rate_limit_event` arrives; that reading is recorded and the policy is asked again, once. Without a canary repository, or when a probe yields no reading, the launch is refused as `probe_failed`.

### Records in the registry

Preflight results and usage readings go through the registry of CLD-M2 (decision of `cloud-mgr`, 2026-11-26): written to the device's table first, then sent to the hub of `cloud.registry-server` with the session records, kept unshared while the hub cannot be reached, and sent again at the next contact (§ Registry, "Reaching the hub").

- **Transport.** `POST /api/v1/cloud-sessions` carries them beside `records`, as `preflights` and `usage` (at most 500 of each), and its answer holds the merged copy of each. `GET /api/v1/cloud-sessions` answers them too, filtered by `account`. A hub built before them answers without them; the device keeps its copies unshared until the hub is upgraded, as for `lands`.
- **Keys and merge.** A preflight record is keyed by `(account, host)`, a usage reading by `account`. Of two copies with one key, the one with the higher time (`checked_at_ms`, `observed_at_ms`) wins, a tie broken by the copy's canonical JSON; so the merge is commutative, associative and idempotent. Every record carries its host, its account and its time, so a record read on another host says where and when it was made.
- **Reading.** Before it decides, the launcher reads the account's records from the hub when one is reachable (merging them into the device's copy), else from the device's copy.
- **Storage.** One table, `cloud_account_records` (`org_id`, `kind` `preflight` or `usage`, `account`, `host`, `at_ms`, `body` the record's JSON, `shared`, `updated_at_ms`), in the CLI's database and the hub's (migration `cloud_launcher`, both backends). Validation: a valid label, host and source at most 256 characters, one line, times not negative, utilization from 0 to 10, at most 512 repositories and 16 checks, details fitted as registry text, nothing secret-shaped.

**Cross-host overshoot** (a known limit, accepted for CLD-M3). Two hosts can both see headroom on one account and both launch. The policy decides from the freshest reading, which the API reports for the whole account, so each host's next reading includes the other's sessions; the overshoot is bounded by the launches in flight between two readings. A reservation shared through the hub is a follow-up.

### Device tables

`cloud_launches` (migration `cloud_launcher`) is the host gate's own log and stays on the device: one row per launch with the launch id, host, account, `batch_id`, `task_key`, repository, revision, `started_at_ms`, `finished_at_ms`, outcome, session id, detail, and the `seven_day` reading the launch was decided by (`usage_observed_at_ms`, `usage_utilization`, `usage_resets_at_ms`) for calibration. The session's own registry record carries the launch facts every host sees.

### Exit codes added

| Code | Meaning                                                          |
| ---- | ---------------------------------------------------------------- |
| 12   | `preflight_failed`: at least one account failed a check          |
| 13   | `launch_refused`: a gate refused the launch (`refusal` names it) |

## Design: cloud sessions as an ACP agent (CLD-M13)

How CLD-AREQ20 is built for Claude Code for web. The CLD-M13 driver wrote this section on 2026-12-10. A point it does not settle is marked **open**, and the answer goes to `cloud-mgr`.

### Shape: `ah acp agent claude-web`

The adapter is an `ah` subcommand that speaks the **agent** side of ACP on its standard input and output (JSON-RPC lines only; logs go to the log file, as for `ah acp client`). Any ACP client starts it the way it starts an agent:

- `ah acp client --acp-agent-cmd "ah acp agent claude-web --account auto"`;
- an access point's `--acp-agent-cmd`;
- an editor's agent-server setting, or a script using an ACP library.

```
ah acp agent claude-web [OPTIONS]

OPTIONS:
  --account <LABEL|auto>   The account of a session whose session/new names none (default: auto)
  --repo <REPO>            The repositories of such a session (repeatable; default: the origin
                           remote of the session's cwd)
  --revision <REF>         The revision a new session starts from (default: the remote's default branch)
  --batch <ID>             The batch id recorded on its sessions (default: acp-<host>)
  --approver <NAME>        Who the client's permission answers are recorded as (default: $USER@<host>)
  --poll-interval-ms <MS>  How often a running turn reads the session (default: 2000; at least 50)
```

The adapter reads the `[cloud]` configuration, the registry and the launcher's state from Agent Harbor's state root, as `ah cloud` does. `ah acp client` starts its agent through `ah agent start`, which removes `AH_HOME` and the daemon coordinates from the agent's environment ([ACP.md § Which daemon a recorded launch reports to](../ACP.md#which-daemon-a-recorded-launch-reports-to)), so the adapter then uses the HOME-derived default root. An operator whose state lives under a custom `AH_HOME` passes it in the command: `--acp-agent-cmd "env AH_HOME=<dir> ah acp agent claude-web …"`.

#### Prompts and the sandbox

Decisions of `cloud-mgr`, 2026-12-10; the operator may override them. The rationale: the agent behind a provider-session adapter runs in the provider's cloud, not in an Agent Harbor environment. It has no `ah` tools, workspace or milestone gates, so instructions written for Agent Harbor's own agents would mislead it.

- **No base prompt.** `ah agent start` (under `ah acp client` or an access point) gives a provider-session adapter neither the base prompt of ANC-AREQ4 nor the notification section. An adapter is recognised by its `--acp-agent-cmd`: after an optional `env` prefix, a program whose name starts with `ah` followed by `acp agent` (`is_provider_session_adapter`). An explicit `--role` is still assembled.
- **A preamble per adapter instead.** `--preamble-file <path>` holds the campaign's rules (such as CLD-AREQ11's git rules). `claude-web` puts it in front of a new session's first message and of every message it posts to a loaded session (one started before the campaign); `chat` puts it in front of the first message of each conversation it starts. A file that cannot be read or holds no text stops the adapter before it serves.
- **The sandbox stays, with a policy for the adapter** that allows exactly its network to its provider origin and its own state (the account's credential dir, the registry, the launcher's slots and clones). Until that policy exists, the adapter is started with `--no-sandbox` (`ah acp client --no-sandbox --acp-agent-cmd "ah acp agent claude-web …"`): the local sandbox denies the provider's API and writes to the state root. The policy is a follow-up (milestone CLD-M13, notes): an egress allowlist is enforced on Linux only so far, and the live checks run on macOS.

It sits under `ah acp` beside `server` (the relay) and `client` (the bridge), because it is the third ACP role Agent Harbor plays: the adapter. The chat providers of CLD-M14 are siblings (`ah acp agent chat`). One adapter process serves any number of sessions, on any accounts: unlike a third-party adapter it holds no login of its own: it gets each account's login from the launcher whenever it needs a client, materialized and refreshed like a launch's when the account's login is held ([§ Held logins behind `AccountLogins`](#held-logins-behind-accountlogins)), else read from the account's config dir ([§ Accounts and their logins](#accounts-and-their-logins)).

The provider-neutral half (the ACP agent, one turn per session, cancellation, error mapping, and the pure mappings from provider events to updates) is the crate `ah-provider-acp`. The Claude Code web half (`crates/ah-cli/src/cloud/acp_agent.rs`) reuses `ah-claude-cloud`'s client, the registry, the launcher of CLD-M3 and the approval answer of `ah cloud approve`; there is no second client.

`initialize` answers `loadSession: true`, prompt capabilities without images or audio, no authentication methods (the logins are Agent Harbor's), and `_meta["agent.harbor"].providerSession = {"version": 1, "provider": "claude-web"}`.

### Session parameters

`session/new` and `session/load` read `_meta["agent.harbor"].cloud` ([ACP.extensions.md § Provider sessions](../ACP.extensions.md#provider-sessions-_metaagentharborcloud)):

| Key        | Meaning                                                               | Default                                  |
| ---------- | --------------------------------------------------------------------- | ---------------------------------------- |
| `account`  | a label, or `auto`                                                    | `--account`                              |
| `repos`    | the repositories, the session's first (the others get patch bundles)  | `--repo`, else the cwd's `origin` remote |
| `revision` | the start revision                                                    | `--revision`                             |
| `batchId`  | the batch recorded on the session                                     | `--batch`, else `acp-<host>`             |
| `taskKey`  | the task key recorded on the session                                  | the ACP session id                       |
| `issue`    | the issue path the patch bundles are written beside (several `repos`) | none                                     |

The client's MCP servers are ignored (logged): the session runs in Anthropic's cloud and cannot reach them.

### The mapping

| ACP                          | Cloud session                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `session/new`                | Chooses the account (a label must have a passing, fresh preflight and not be waiting on its limit; `auto` asks the depletion policy, probing stale readings once and, when no account is usable, letting an account that waits on its limit claim a banked reset with a queue depth of 1 (CLD-AREQ17)), exactly as steps 1 and 2 of [`ah cloud launch`](#ah-cloud-launch-cld-areq7); the repositories are checked at launch. A refusal fails the request with its code. Nothing is launched yet. The answer's id is `acp-<uuid>` (or the id an ACP server offered in `_meta.sessionId`), and its `_meta` names the account, repositories, batch and task key, with `state: "not-launched"` |
| first `session/prompt`       | Launches the cloud session with the prompt's text as its first message, through the launcher (steps 2 to 6: the account's login, the gate again over the repositories, checking any the preflight did not cover ([§ A repository on its first launch](#a-repository-on-its-first-launch)), the environment, the host gate, the shared clone, the pty, the registry record, and the wait for the sandbox ([§ Provisioning and the container limit](#provisioning-and-the-container-limit)), whose refusal fails the prompt as `capacity_refused`). It sends a `session_info_update` naming the cloud session, then follows the turn                                                         |
| later `session/prompt`       | Reads the session (an archived one fails with `session_archived`), posts one user event (`POST …/events`), and follows the turn                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |
| `session/update`             | The events of the turn, read by the events walk from the last cursor every `--poll-interval-ms` (§ Events as updates)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `session/request_permission` | An unanswered `can_use_tool` `control_request` (§ Permission requests)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| `session/load`               | Attaches to an existing cloud session: the ACP session id is the cloud session id (`session_…`, `cse_…`). It replays every event as updates (user messages included), sends the state, and answers. Later prompts post to it                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| `session/cancel`             | Ends the running turn at once (`cancelled`) and posts an `interrupt` control request (§ Cancelling)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `_ah/cloud/archive`          | `{"sessionId"}` (the ACP id): `POST …/archive`, and answers `{"sessionId", "cloudSessionId", "archived": true}`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |

The ACP session id of a `session/new` stays its own for the connection; the cloud session id is announced in the `session_info_update`s (`_meta["agent.harbor"].cloud.sessionId`), so a client that wants to attach to it again later loads it by that id. **How provider-web sessions start** (decision of `cloud-mgr`, 2026-12-10). A cloud session is created with its first message, so `session/new` cannot create it without a prompt: `session/new` only gates the account (and settles the repositories), and the first `session/prompt` launches the cloud session. The same holds for the chat providers (CLD-M14), whose conversation is created by its first message.

Every read records the session in the registry as `ah cloud status` does; the launch records the launch facts of CLD-AREQ1. A registry failure is logged and never fails the turn.

**Accounts of a loaded session.** `_meta["agent.harbor"].cloud.account`, else the account the local registry holds for the session, else `--account` when it is a label. Otherwise the load fails with `account_unknown`.

### Events as updates

| Event                                                                            | Update                                                                                                                                                                                                        |
| -------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `assistant` `text` block                                                         | `agent_message_chunk`                                                                                                                                                                                         |
| `assistant` `thinking` block                                                     | `agent_thought_chunk`                                                                                                                                                                                         |
| `assistant` `tool_use` block                                                     | `tool_call` (`toolCallId` = the block's id, title `<tool>: <command, path, pattern, URL or description>`, the ACP kind of the tool, status `in_progress`, `rawInput`). A `TodoWrite` call also sends a `plan` |
| `user` `tool_result` block                                                       | `tool_call_update`: `completed`, or `failed` when `is_error`; its text as content, cut at 64 KiB                                                                                                              |
| `user` text message                                                              | `user_message_chunk` when replaying; live, only a message neither this adapter posted (matched by its `uuid`) nor the launch prompt, so a message sent from the web UI still shows                            |
| `system` `task_started` / `task_notification` of a tool call                     | `tool_call_update` of that call (`in_progress`; `completed` or `failed`)                                                                                                                                      |
| `rate_limit_event`                                                               | `session_info_update` whose `_meta` carries the reading (below)                                                                                                                                               |
| `result`                                                                         | ends the turn (§ Following a turn)                                                                                                                                                                            |
| everything else (`system` bookkeeping, `env_manager_log`, other control traffic) | nothing                                                                                                                                                                                                       |

**State and limits** use ACP's `session_info_update`: `title` is the session's title, `updatedAt` its `last_event_at`, and `_meta["agent.harbor"].cloud` holds `sessionId`, `url`, `account`, `state` (the CLD-AREQ2 state), `stateDetail`, `statusLine`, `branches` and `rateLimit` (`status`, `rateLimitType`, `resetsAt` and `windows`, each window's `utilization`, `resetsAt`, `status`). One is sent whenever any of them except `updatedAt` changes.

### Following a turn

Each read takes the events after the cursor, sends their updates, then reads the session and derives its state from the session and the rate-limit and control events read so far (`derive_state`). A transport error or a 5xx answer is retried at the next read; any other error fails the turn with its code. The turn ends:

1. at a `result` event after the turn's own message: `max_turn_requests` for `error_max_turns`, otherwise `end_turn`; the response's `_meta["agent.harbor"].cloud` carries the state, `result` (the subtype) and `isError`;
2. when the state is `waiting-limit` or `archived`: `end_turn`, the state in `_meta` (a limit's reset is in `rateLimit`; the follow-up after the reset stays the watcher's, CLD-AREQ11);
3. when the state is `failed`: the request fails with `cloud_session_failed`;
4. when the worker has shown activity in the turn and is then `idle` or `finished` for two consecutive reads without a `result`: `end_turn`;
5. on `session/cancel`: `cancelled`.

There is no time limit: a cloud turn may run for hours, and the client cancels when it wants to.

### Permission requests

A `can_use_tool` request that no `control_response` answers is asked once, oldest first, before the turn reads on. The policy is `ah cloud approve`'s ([§ Approvals](#approvals-ah-cloud-approve-cld-areq3-cld-areq11)), because the client answering is an approver like the operator at `ah cloud approve`:

- The options are `deny` (`reject_once`) always, and `allow` (`allow_once`) only when a `[[cloud.approval.rules]]` entry allows the request. The tool call is the request's `tool_use_id` (else `permission-<request id>`), given the title and kind a `tool_call` gets, with the request's input; `_meta["agent.harbor"].cloud` names `requestId`, `toolName` and `allowRule` (or, without one, `allowRefused`).
- An option that was not offered is a deny: an `allow` chosen without a rule is never posted as an allow.
- A request an `auto` rule allows is answered by the adapter without asking, as the watcher answers it, by `ah-acp@<host>`.
- The answer is posted and recorded by the same function as `ah cloud approve`: the `control_response`, and a `cloud.approval-answered` event in the watcher's log naming the approver (`--approver`, else `$USER@<host>`), the decision and the rule. A `tool_call_update` then reports the decision.
- A cancelled request answers nothing; the session stays `waiting-approval` and the turn ends `cancelled`.
- The repository-attach approval (`waiting-github`, the `add_repo` tool) is asked like any other, and allowed under a rule that names the tool.

Answering an approval through the API works live (2026-12-10, `ah cloud approve` on m1-mini).

### Pending approvals and new messages

A user message posted while a session waits on an approval supersedes the request: live on 2026-12-10, `ah cloud send` to a session waiting on `add_repo` took it to `running`, and such a session may ask again. **The pending approval wins:**

- **The adapter** reads the session before it posts a later prompt, asks the client about every open request (as in a turn), posts the answers, and only then posts the message. A cancelled request ends the turn `cancelled` and posts nothing.
- **`ah cloud send`** refuses a session whose state is `waiting-approval` or `waiting-github`: exit 17, `approval_pending`, naming the pending tool and command, nothing posted. `--supersede-approval` sends anyway, for the case CLD-AREQ11 names, a request that expired and is re-asked with a follow-up.
- **The watcher's limit follow-up** is sent only to `waiting-limit` sessions, which have no pending approval.

Tests: `acp_prompt_answers_a_pending_approval_before_posting` (`crates/ah-cli/tests/cloud_acp.rs`), `send_refuses_while_an_approval_is_pending` (`crates/ah-cli/tests/cloud_cli.rs`) and `add_repo_tool_approval_is_waiting_github` (`crates/ah-claude-cloud/src/state.rs`).

### Cancelling

`session/cancel` ends the turn at once and posts `{"type": "control_request", "request_id": "interrupt-<uuid>", "request": {"subtype": "interrupt"}}`, the stream-json control protocol's interrupt (the worker's `system/init` lists `interrupt` capabilities). **Unverified live**: whether a cloud worker stops on it is the live check's; a worker that ignores it finishes its turn, and the next prompt's turn shows what it did.

### Errors

A refusal or failure is a JSON-RPC error whose `data` is `{"code", "message"}` with the code of this spec (`no_preflight`, `preflight_failed`, `no_usable_account`, `account_waiting_limit`, `launch_failed`, `session_archived`, `login_expired`, `cloud_session_failed`, …). The JSON-RPC code is -32602 for a refused parameter (`no_repository`, `invalid_account`, `account_unknown`, `invalid_session_id`, `turn_in_progress`), -32000 (ACP's authentication required) for `login_missing` and `login_expired`, -32002 (ACP's resource not found) for `not_found` and `unknown_session`, and -32050 for everything else. A second `session/prompt` while a turn of the session runs is `turn_in_progress`.

### Tests

Real ACP on one side and the fixture API server on the other (`crates/ah-cli/tests/cloud_acp.rs`): the real `ah` binary as the adapter, a stateful fixture of the cloud-session API on 127.0.0.1 that answers posted events the way a worker does, and the fake `claude` of the launcher's tests. The ACP client is the SDK's `ClientSideConnection`, or `ah acp client` for the bridge test.

| Test                                                           | Shows                                                                                                                                                                     |
| -------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `acp_session_new_launches_a_cloud_session_and_streams_updates` | `session/new` gates the account; the first prompt launches through the launcher and the turn's text, tool call, result and state arrive as updates                        |
| `acp_prompt_posts_one_user_event`                              | a later prompt posts exactly one user event with its text, and that message is not echoed back                                                                            |
| `acp_permission_request_round_trip`                            | a `can_use_tool` request becomes a permission request offering allow under a rule, and the allow is posted as the `control_response`; without a rule only deny is offered |
| `acp_session_load_attaches_to_an_existing_cloud_session`       | load replays the history and a later prompt posts to that session                                                                                                         |
| `acp_limit_event_surfaces_as_an_update`                        | a rejected `rate_limit_event` arrives as a `session_info_update` and the turn ends `waiting-limit`                                                                        |
| `acp_client_bridge_drives_the_cloud_agent_end_to_end`          | `ah acp client --non-interactive` drives the adapter through a launch, a tool call, a permission request and the end of the turn                                          |

### Live check (m1-mini, `cloud-accounts@cloud-mgr`)

With a full login under a `<label>-cloud` account and a passing preflight on the canary repository: `ah acp client --non-interactive --acp-agent-cmd "ah-acp acp agent claude-web --account <label>-cloud --repo https://github.com/agent-harbor/ah-cloud-canary" --prompt "<task>"`, then a follow-up prompt through an SDK client, an approval, a cancel and an archive.

Run on 2026-12-10 against a copy of m1-mini's state root (build `cld-acp` `efd851e000`), it verified: the bridge drove a whole session (a `Write` and a `Bash` tool call with their updates, the reply, and `session_info_update`s naming the cloud session); `session/load` replayed the history and a follow-up turn ended `end_turn`; `_ah/cloud/archive` archived the sessions (each log ends with a `control_request` of subtype `end_session`, reason `archived`); and the launch prompt began with the `--preamble-file` text and carried no Agent Harbor base prompt. Still **unverified live**: the `control_response` answer, because no session asked for an approval (sessions in the `ah-cloud` environment do not ask; a check needs an environment that does), and the `interrupt`, because the worker ran the long command in the background and the turn ended before the cancel (a check needs a command the worker must run in the foreground). The bridge needed three things the design does not yet provide: running outside the calling agent's session (`issues/2026-12-11-ah-acp-client-run-inside-an-agent-session-resumes-that-session-instead-of-starting-its-own.org`), the caller's git credentials in the adapter's environment (`issues/2026-10-12-an-agent-in-an-ah-managed-home-cannot-authenticate-git-to-private-remotes.org`), and `--claude-config-dir` on `ah cloud status` and `log` (`issues/2026-12-11-ah-cloud-read-commands-ignore-account-when-choosing-the-login.org`).

## Design: launching through the operator's browser (CLD-M15)

How CLD-AREQ22 is built: which writes go through the operator's own browser and which through the CLI login. The CLD-M13 driver wrote this section on 2026-12-10 from `cloud-drain`'s live measurements on m1-mini that night (requested by `cloud-mgr`). A point it does not settle is marked **open**.

### What the page's JavaScript can do (measured 2026-12-10)

The route: a background window of the operator's Chrome profile (`open -g -na "Google Chrome" --args --profile-directory=<profile>`), driven with Chrome's AppleScript `execute javascript`, which runs same-origin `XMLHttpRequest`s carrying the profile's cookies (the trusted-device cookie included). It needs no rendering and no focus, and it works with the screen locked.

| Write              | From the page                                                                                                                                                                   | Shape                                                                                                                                                                                                                                                                                                                                                                               |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| A user message     | **works**: 200 `{"results": [{"sequence_num"}]}`, and the session resumes at once                                                                                               | `POST /v1/code/sessions/<id>/events`, header `anthropic-version: 2023-06-01`, body `{"events": [{"event_type": "user", "payload": <the user payload of § Request shapes>}]}`. Without `event_type` the answer is 400 `events[0]: event_type is required` (the bearer route takes the payload alone)                                                                                 |
| An approval        | **works**                                                                                                                                                                       | the same call with `{"event_type": "control_response", "payload": <the control_response payload of § Approvals>}`: `behavior: "allow"` with the request's input as `updatedInput`, or `"deny"` with a `message`                                                                                                                                                                     |
| Creating a session | **refused**: 429 `rate_limit_error`, before any validation, twice (an empty body, and a complete one sent with `anthropic-client-platform: web_claude_ai`); not retried further | `POST /v1/code/sessions` with `{title, environment_id, config: {sources, outcomes, model, effort_level, permission_mode, append_system_prompt, …}, events: [...]}`. The web app sends the initial settings as `control_request` events (`set_permission_mode`, `set_model`, `apply_flag_settings {effortLevel}`), then the user message. `mcp_connector_ids` is added by the server |

Capacity, measured on the same night: a session whose worker is `requires_action` and has been idle for more than about 30 minutes holds no container, so a launch counts only running sessions and recently waiting ones against an account's concurrency.

### The design: send and approve through the page, create through the CLI login

- **Creating** a session goes through the CLI login route only: the launcher of CLD-M3 (`claude --cloud` in the pty, with the account's full login in its config dir), never through the page, which is refused with the 429 above. An account that has no full login therefore cannot get a new session; its existing sessions are still driven through the page. **Open:** whether the 429 for cookie clients lifts; it is retried no more than once a day, and a create that succeeds through the page is a new measurement to record here, not a route to switch to unannounced.
- **Writes to an existing session** (a user message, an approval) go through a session writer chosen per account: the bearer route of `ah-claude-cloud`'s client where the account holds a full login, or the page route where it does not or where the bearer route is refused as `trusted_device_required` or "needs a recent sign-in" (CLD-AREQ22). The page route sends the same payloads, wrapped with their `event_type`. `ah cloud send`, `ah cloud approve`, the watcher's follow-ups and `auto` answers, and the ACP adapter of CLD-M13 all write through the account's writer, so a page-route account is driven like any other; the rules of § Pending approvals and new messages apply unchanged.
- **Reads** stay where CLD-AREQ22 puts them: the API (where a login exists) or the automation profiles' web session, never the operator's window.
- **The window:** one background window per account in the operator's profile, opened with `-g` and never raised or focused; the operator's other windows and tabs are not touched. The page JavaScript is a fixed, reviewed script per write kind that takes its arguments as JSON (the session id, the payload), never text assembled from session output, and returns the HTTP status and body.
- **Configuration:** `cloud.accounts.<label>.write-route = "auto" | "api" | "browser"` (default `auto`: the API when the account holds a full login, else the browser), and `cloud.accounts.<label>.browser-profile = "<Chrome profile directory>"`, required for the browser route.

**Tests (CLD-M15):** the page route's request body (with `event_type`) for a message and for an approval, built by the same payload functions as the bearer route; the writer choice for each `write-route` value and login state; a fixture `execute javascript` runner (the AppleScript call is the provider boundary) that records the script's arguments and returns the measured answers (200, 400 without `event_type`, 429 on create); and a launch on a page-route account refused with a named reason instead of being attempted through the page.

## Design: WebUI chat providers as ACP agents (CLD-M14)

How CLD-AREQ20 is built for the chat providers of `ah ask` (ChatGPT, Claude.ai, Gemini, Grok). The CLD-M14 driver wrote this section on 2026-12-10, after CLD-M13, behind the same agent core (`ah-provider-acp`).

### Shape: `ah acp agent chat`

```
ah acp agent chat --service <chatgpt|claude|gemini|grok> [OPTIONS]

OPTIONS:
  --browser-profile <NAME>  The Agent Browser Profile (default: the best profile signed in to the
                            service, as `ah ask` chooses)
  --thinking <LEVEL>        The reasoning level of a session that names none (instant, think,
                            xthink, deep-think)
  --incognito               Temporary (no-memory, no-history) chats unless a session says otherwise
  --turn-timeout <SECS>     The limit of one turn (default: 1200)
```

One ACP session is one provider conversation, and each `session/prompt` is one `ah ask` turn: the adapter runs the spawn, ready, `submitResearchBrief` and shutdown that `ah ask` runs against the Electron automation host (`submit_chat_turn` in `crates/ah-cli/src/cloud_coding.rs`, shared with `ah ask`), with the profile `ah ask`'s discovery chooses and the display session it ensures. The host's streamed `researchBriefEvent`s become `session/update`s as they arrive.

| ACP              | Chat provider                                                                                                                                                                                                                                                                                         |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `initialize`     | `loadSession: false`; `_meta["agent.harbor"].providerSession.provider = "chat:<service>"`                                                                                                                                                                                                             |
| `session/new`    | Resolves the profile (`no_profile` when none offers the service) and reads `_meta["agent.harbor"].chat`: `conversationId` (continue an existing conversation), `thinkingLevel`, `incognito`. Nothing is sent to the provider; a conversation is created by its first message. The id is `chat-<uuid>` |
| `session/prompt` | One turn: the first creates the conversation, each later one continues it by the `conversationId` the previous turn answered. Ends `end_turn` with `_meta["agent.harbor"].chat = {service, conversationId, model}`, also sent as a `session_info_update`                                              |
| `session/cancel` | Kills the turn's automation host (its process group) and ends the turn `cancelled`; the provider may still finish the answer in its own UI                                                                                                                                                            |
| permissions      | none: a chat provider asks for no tool approval                                                                                                                                                                                                                                                       |

`session/load` is not offered: replaying a conversation would mean reading its whole history through the page, which `ah ask` does not do per turn. A client continues a conversation by naming it in `session/new`, and the model keeps its own context.

### Stream events as updates

The events are the host's `ChatStreamEventJson` (`electron-app/src/main/browser-automation/adapters/types.ts`), read as JSON so an event kind the host adds later maps to nothing instead of failing the turn (`ah_provider_acp::chat`):

| Event                                           | Update                                                                           |
| ----------------------------------------------- | -------------------------------------------------------------------------------- |
| `text_delta`, `code_delta`, `artifact_delta`    | `agent_message_chunk`                                                            |
| `code_block_start` / `code_block_end`           | an `agent_message_chunk` opening (with the language) or closing a Markdown fence |
| `thinking_delta`                                | `agent_thought_chunk`                                                            |
| `research_plan_created`, `research_step_update` | `plan` (the steps, each step's status)                                           |
| `tool_call_start` / `tool_call_end`             | `tool_call` / `tool_call_update` (`completed`, or `failed` when not `success`)   |
| `research_source`, `citation`                   | listed after the answer as `[n] <title> <url>` in one last chunk                 |
| `image_generated`                               | a Markdown image in an `agent_message_chunk`                                     |
| `completed`                                     | ends the turn                                                                    |
| `failed`                                        | fails the request with the event's `errorCode` (lower case) or `chat_failed`     |

A host that streams no text still answers with the whole reply, which is then sent as one chunk. A profile that is not signed in fails the turn with `not_authenticated` (ACP's authentication required); the adapter does not run `ah ask`'s interactive re-login, which needs an operator.

### The first provider: ChatGPT

ChatGPT's automation is the most complete today: the largest adapter, DOM-fixture tests of its answer and submit flows, deep research, and the reasoning-level selection. `webui_provider_acp_prompt_round_trip` (`crates/ah-cli/tests/chat_acp.rs`) drives the real `ah` adapter with an SDK client through two turns of a ChatGPT conversation, against a stand-in automation host (`AH_ELECTRON_PATH`) that replays a ChatGPT turn's stream: it checks the chunks, the code fences, the citation, the end of the turn, and that the second turn continues the first's conversation. **Open:** the milestone asks for recorded page fixtures, which would run the real host against recorded chatgpt.com pages. The host has no origin override for a provider (its adapters navigate to `https://chatgpt.com` itself), so that test needs one first; until then the host's page handling is covered by its own DOM-fixture tests and the adapter by the stand-in.

The other providers need no adapter code: `--service claude|gemini|grok` takes the same path; each is enabled for use by a live round trip on m1-mini.

## Design: live full login, canary and held logins (CLD-M6)

How the first live run is unblocked: the full-login mint against the live authorize page, the canary under the cloud sessions' GitHub proxy, and the held logins behind `AccountLogins`. The CLD-M6 driver wrote this section on 2026-12-10. A point it does not settle is marked **open**, and the answer goes to `cloud-mgr`.

### The mint against the live site (CLD-AREQ6)

`https://claude.com/cai/oauth/authorize` answers `307` to `https://claude.ai/oauth/authorize?…` for everyone, and Claude Code 2.1.322 declares `CLAUDE_AI_ORIGIN: "https://claude.ai"` beside that URL. The mint of 0.6.22 accepted only the authorize URL's origin and stopped on the hop ("the page moved to <https://claude.ai> instead of <https://claude.com> [not-signed-in]"). The consent page is now recognised on either **consent origin**, and claude.ai's sign-in page on a consent origin (`/login?reauth=1&from=logout&returnTo=/oauth/authorize…`) is `reauth-required`, never consent ([Credential-Minting-and-Sync.md § Full-Login Consent Mint and Custody](../Credential-Minting-and-Sync.md#full-login-consent-mint-and-custody-cld-m1), step 2). The re-login (CLD-M8) answers `reauth-required` with a forced email sign-in, because claude.ai's home may look signed in while the authorize step still asks to sign in; live, an imported session always lands there, so the email sign-in precedes every consent.

**A person clicks Authorize.** claude.ai's Authorize mints an hCaptcha-backed attestation that automation does not get (live, 2026-12-10), and Agent Harbor does not work around it. The mint therefore hands the recognised consent page to a person in the visible window and waits for their click (`--consent-by person`, the default; [Credential-Minting-and-Sync.md](../Credential-Minting-and-Sync.md#full-login-consent-mint-and-custody-cld-m1) step 2). Since a person is at the window anyway, `ah credentials mint` also hands them a sign-in page met on the way (`reauth-required`, `not-signed-in`): they sign in there by the email link, the window returns to consent (or the driver reopens the authorize page from claude.ai's landing page), and the click follows. A re-login does not: it stops at the sign-in page and signs in by email itself (CLD-M8). That click is the "interactive login once per account" of CLD-AREQ6, and a re-login needs it again; the sign-in before it and the exchange, custody, refresh and materialization after it stay automated. Routing the request to the person as a fleet-attention item is **open**; today the mint names the window on stderr.

**Labels (decision D1 of `cloud-mgr`, 2026-12-10).** Every hub Claude account holds a `claude setup-token`, which the remote LLM proxy serves. A full login is minted under the parallel label `<label>-cloud` (`ah credentials mint --provider claude --full-login --account <label>-cloud --browser-profile <profile>`), which is also the cloud account's label, linked to the hub account by `cloud.accounts.<label>-cloud.limits-account = "claude:<label>"`. A mint that names a setup-token account is refused before any browser starts (`setup-token-account`), naming that remedy.

### The canary (CLD-AREQ5)

The session's prompt asks it to push `claude/canary-<account>` at the default branch's tip and not to delete it. The launch host's half (`ah_claude_cloud::preflight::run_canary`), with the host's own git credentials (its credential helper; `GIT_TERMINAL_PROMPT=0`, so a host without credentials fails rather than prompts):

1. `git ls-remote --heads <canary repository> refs/heads/claude/canary-<account>`; a listed branch is a leftover of an earlier run whose delete failed, and is deleted first, so a later listing can only be this session's push. A leftover that cannot be deleted stops the canary before any session is launched.
2. The session is launched and followed to its end (as before).
3. The branch is listed again. When it is listed, the host deletes it (`git push <canary repository> :refs/heads/claude/canary-<account>`, run in an empty scratch repository that is removed afterwards) and lists it once more.

The check passes when the session stopped `finished` or `idle`, the remote lists the branch after the session, the session recorded the push (`current_branches` names the branch, or its events show a successful push tool result naming it), and the host's delete succeeded and the branch is no longer listed. A failed delete fails the check, naming the branch and git's reason. Requiring the push in the session's own record as well as on the remote ties the branch to this session; `current_branches` alone is not required because whether a push to a branch the session never checked out appears there is **unverified live**.

### Held logins behind `AccountLogins`

`ah cloud preflight` materializes each account's login before its checks run, `ah cloud launch` before the launch and before each probe, and `ah cloud watch` before each pass (below) (`ah_credentials::claude_full_login::materialize_cloud_login`): the Claude account of the credential registry named by the label, refreshed under the held-login lock when its access token expires within the 30-minute launch margin, written with the placeholder refresh token, and with `oauthAccount.accountUuid` and `oauthAccount.organizationUuid` seeded in `.claude.json` from the profile endpoint (the preflight's GitHub calls need the organization, and the held login records only fingerprints). The profile's account must be the one the held login records. A login that cannot be materialized fails the preflight's `login` check, or refuses the launch as `no_login`, naming the credential store's code; a login that needs a new sign-in names `ah credentials relogin <label>`. Materialization runs only on the login's holder (`not-held` elsewhere), so these commands run there. On macOS, Claude Code reads a Keychain item before the file (`Claude Code-credentials-<sha256(dir)[:8]>` for a `CLAUDE_CONFIG_DIR`); the item must be absent for a launch to use the materialized login, which the live run on m1-mini checks.

**`ah cloud watch`.** Given `--account <label>` and no `--claude-config-dir`, when the credential registry holds a Claude account named by the label, the watch materializes that login the same way before every pass and builds the pass's client from it, so a watch never outlives its access token. A materialization that fails at the start ends the watch as `login_missing`; one that fails at a later pass is reported and retried at the next (`login_unavailable`). Otherwise the watch reads the login it is given, as before, and never refreshes it. The read commands (`list`, `status`, `log`, `send`) do not materialize; one watcher over every account is CLD-M12's.

### The environment of a launch

Each account has its own cloud environments (`GET /v1/environment_providers`, `x-organization-uuid`, paged by `limit` and `after_id` while `has_more`; read from the 2.1.322 binary's `fetchEnvironments` on 2026-12-10). `claude --cloud` starts a session in the environment of the setting `remote.defaultEnvironmentId` when the account's list holds it, and otherwise in the list's first `anthropic_cloud` environment, the account's `Default`; the setting is read from the policy, flag and user settings, and a `CLAUDE_CONFIG_DIR`'s user settings are its `settings.json`. (`--environment` names self-hosted runner pools only.)

So a launch runs in the configured environment by the setting: `cloud.accounts.<label>.environment`, else `cloud.launch.environment`, is an environment id or the name of exactly one of the account's environments (`ah-cloud`). Before the host slot is taken, the launcher lists the account's environments with its login and resolves the value; a value it cannot resolve (no such id or name, two environments of that name, the list call failing, no organization) refuses the launch as `environment_unavailable`, naming what the account has. Under the clone's lock, beside the trust entry, it sets `remote.defaultEnvironmentId` in the account's `settings.json` (an atomic rewrite keeping every other key, mode `0600`). The launch's answer carries `environment`, the id used. With neither key set, the launcher leaves the choice to Claude Code. The session reports its environment as `environment_id` (`GET /v1/code/sessions/{id}`, seen live): after a launch with a configured environment, the launcher reads it back into the answer's `environment_seen` and warns when it differs. A live canary on `zk-metacraft-labs-com-cloud` (2026-12-10) ran in that account's `ah-cloud`.

### A fresh config dir and first-run screens

A `CLAUDE_CONFIG_DIR` that has not completed Claude Code's onboarding stops `claude --cloud` at its first-run screens under the launcher's pty: the banner, "Let's get started." and the text-style picker, which waits for input (seen live on 2026-12-10, where the preflight's canary ran into the 180-second launch timeout). Before each run, beside the trust entry, the launcher sets `hasCompletedOnboarding: true` in the account's `.claude.json`, and `theme` (`dark`) when the file has none, keeping every other key. A first-run screen that still shows ("Choose the text style", "Select login method", "Let's get started", the security notes) ends the run at once as `onboarding_required` (exit 5), never a timeout.

### A repository on its first launch

A preflight checks the repositories it is given; an account's queue spans many more (about 60 on one account, 2026-12-10). So `ah cloud launch` checks a repository its account's newest preflight did not cover, as long as that preflight passed and is fresh: it runs the `repo-access` check (§ `ah cloud preflight`) for the missing repositories with the account's login, after reading the account's GitHub connection for the check's token-sync rule. When they pass, it records the preflight again with them added (from this host, with the check's detail extended and `checked_at_ms` one millisecond later, so this copy wins the registry's merge and the preflight's age is unchanged) and launches; the next launch in those repositories needs no check. When one fails, the launch is refused as `repo_access_failed`, naming the repository. `launch --account auto` chooses among accounts whose preflight passed and is fresh, whatever repositories it covered; the chosen account's launch then checks the rest. A preflight lists at most 512 repositories.

### Provisioning and the container limit

Each step the worker runs for a session (`provision`, `clone`, `setup_script`, `start_cc`) is an `env_manager_log` event whose `payload.data.extra` carries `step_id` and `step_status` (`started`, `completed`, `failed`). Each organization has a limit on sandboxes at once. Past it, the `provision` step of a new session, or of a follow-up to an idle one, fails with `provision_limit_category: "org_container_limit"` (`provision_error_category: "rate_limited"`, content "Too many tasks at once. Try again in a few minutes."), while the session's list row stays `finished` or `idle` (captured live on 2026-12-10). So neither the launch's three lines nor an accepted message says the work started:

- **`launch`** follows the new session's events (every 2 seconds, for at most `cloud.launch.provision-wait`, default `60s`) until its newest `provision` step completes or fails, or the session answers (a reused sandbox logs no step). The container limit refuses the launch as `capacity_refused` (exit 13); any other failed provision is `provision_failed` (exit 5). Either way the session's record is set `failed` with the provision's category and content. A provision that does not end in time is unknown, never assumed failed, and the launch succeeds. The canary and the probe are launches, so a full account fails its preflight's canary naming the refusal.
- **`send`** to a session that was not running follows the events after its message the same way (`--provision-wait <secs>`, default 60; 0 does not follow) and answers `capacity_refused` (exit 13) or `provision_failed` (exit 5) instead of success; the message itself was delivered.

The depletion policy does not yet count sandboxes per account; a launch refused this way is the signal to drain another account (D3).

### Tests

Hermetic, against `ah-cred-test-server`'s simulated provider and real Chromium, real git and real files: `full_login_consent_is_handed_to_a_person` (the driver does not click; the test plays the person through the provider and the browser's redirect), `consent_follows_the_claude_com_redirect_to_claude_ai` (a real cross-origin `307` from `127.0.0.1` to `localhost`; without the second origin it fails as 0.6.22 did), `claude_ai_login_page_after_redirect_is_not_signed_in`, `setup_token_target_refused_before_the_browser` (the browser is a script that records each start), `canary_passes_on_push_and_the_launch_host_deletes_it` (a local bare repository whose `pre-receive` hook refuses the session's deletions, as the proxy does) and `account_logins_materialize_the_held_login` (a preflight and a watch pass, each refreshing the held login under the lock; the launch shares the preflight's code path), `full_login_sign_in_is_handed_to_a_person`, and `launch_runs_in_the_configured_environment` (the fake `claude` records the `settings.json` it was started with; an unknown name refuses before any run), `a_fresh_config_dir_is_onboarded_and_a_first_run_screen_is_named`, and `launch_past_the_container_limit_is_capacity_refused` (the captured failed-provision event). The live checks run on m1-mini, operator-observed: the mint of one account, its consent page's locators, `ah cloud list` with the materialized login, and the absence of the Keychain item.

## Design: banked resets (CLD-M10, CLD-M11)

How CLD-AREQ10 (as amended on 2026-12-10) and CLD-AREQ17 are built. The CLD-M10/M11 driver wrote this section on 2026-12-10. A point it does not settle is marked **open**, and the answer goes to `cloud-mgr`.

### The two calls and the two routes

The calls, as the Claude Code 2.1.322 bundle makes them (read on 2026-12-10, its `cedar_ember` client module) and as claude.ai's usage page makes them (seen live on 2026-12-10):

| Call            | Shape                                                                                                                                                                                                                                                                                                   | Answer                                                                                                                                                                                                                                                          |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Read the grants | the usage body with `cedar_ember=1&skip_spend=1` (Claude Code also sends `at_wall=1&skip_spend=1` at a limit)                                                                                                                                                                                           | the usage body; its `cedar_ember` member is `{eligible, at_limit?, grants: [{id, type, resets_left, resets_total, usable_now, use_requires_limit (default true), clears: [<window>], ends_at, paused?, …}], next_grant_id, weekly_resets_at?, cooldown_until?}` |
| Claim one reset | `POST …/api/organizations/<org>/reset_rate_limits` with `{"program": "cedar_ember", "grant_id", "request_id"}` (25-second timeout in the bundle). The bundle refuses a grant id outside `^[a-z0-9_-]{1,40}$` and a request id outside `^[A-Za-z0-9_-]{1,64}$`, and so do `ah` and the page script below | `{result, reason?, resets_left?, cleared?, weekly_resets_at?, cooldown_until?}`; `result` is `reset`, `already_used`, `not_limited`, `cooldown`, `ineligible` or `unavailable`, and the bundle reads any other value as `unavailable`                           |

**The route** (`ah_claude_cloud::resets::ResetsRoute`; `--route`, default `web`):

- **`web` (the default, CLD-AREQ12).** claude.ai's own requests, `GET https://claude.ai/api/organizations/<org>/usage?cedar_ember=1&skip_spend=1` and `POST https://claude.ai/api/organizations/<org>/reset_rate_limits`, made from inside the account's claude.ai page in its Agent Harbor browser profile (`cloud.accounts.<label>.browser-profile`) with the page's own session. `ah` runs the usage runtime's `resetsRead()` or `resetsClaim()` (`crates/ah-cli/src/browser_usage_runtime.js`) through `ah browser run-script` in a fresh headless instance of the profile, as the account-limits browser collector does: the page loads Settings > Usage, a signed-out page answers before any request, `<org>` comes from `GET /api/organizations`, and no cookie or token leaves the browser. A second use of the profile is refused while one holds it. On a host whose Agent Harbor app predates durable browser instances (m1-mini, 2026-12-11), the named instance is not kept, and `run-script --instance` exits 69 with nothing on stdout. The script is then rerun once in the one-step form (`run-script --profile`, which starts its own instance). That is safe even for a claim, since the first run never reached the script. On such a host the one-step run leaves the instance it started running, holding the profile, so the instance the envelope names is killed afterwards when that run created it (`instance_created`); an instance it reused is left alone. The form that ran is logged. This is where the measured claims succeeded and where the grants are visible.
- **`bearer`.** The full login's token against `https://api.anthropic.com` (`/api/oauth/usage?…` with `anthropic-beta: oauth-2025-04-20`; the claim's path under `/api/organizations/<org>/`). Measured on 2026-12-10 (`live_usage_request_variants_compared`, six reads of two accounts with Agent Harbor's own client identity): every variant answers the windows and no `cedar_ember` member, while the same accounts' web reads show their grants. It is kept for comparison only. `ah` never presents another client's identity to reach data the server gives only to that client (cloud-mgr, 2026-12-10).

**`weekly_resets_at` and `cooldown_until`.** The bundle's answer schema accepts both members, but its claim function returns only `weekly_resets_at` (with `result`, `reason`, `resets_left` and `cleared`); `cooldown_until` is read from the usage body's `cedar_ember` instead. `ah` keeps both from the answer when present. The measured cooldown (about 2 minutes) came from the usage page, not from a claim answer.

**What the live claims showed** (CLD-AREQ17's measurement, three claims on m1-mini): every grant had `use_requires_limit: false`; a claim zeroes the cleared window without moving its `resets_at`, `resets_left` drops by one, `next_grant_id` becomes null and a cooldown of about 2 minutes follows, during which other grants read `usable_now: false`.

### Readings (CLD-M10)

`ah cloud resets read [--account A …] [--read cedar_ember|at_wall|plain] [--route web|bearer]` reads each account (every configured account by default) through the route (above), and:

1. parses the body with the account-limits parser (`ah_account_limits::read_usage_reading` and `parse_anthropic_limit_resets`). Every grant is kept as a `ClaudeResetGrant`: `id`, `type` (one of `session`, `weekly`, `full`, else none), `resets_left`, `ends_at`, `clears` (known window names only), `usable_now`, `use_requires_limit` (absent reads `true`) and `paused`. The id is kept only for the claim: no window, log line or `Debug` output carries it;
2. records the account's `five_hour` and `seven_day` windows as a usage reading of the registry (§ Usage readings), source `<route>-usage:<variant>`; a window at 99 % or more, or `rejected`, is recorded `rejected`. This is a third source of readings beside the sessions' `rate_limit_event`s and `ah account-limits`, and it needs no probe session;
3. records the body's windows in `ah account-limits` under the account's `limits-account` (Account-Limits-Dashboard.md § Banked resets): the banked-reset row and the **banked-expiry row** (`reset_credits_expiry`: every banked reset, and when the soonest expires);
4. prints each grant (`--json`: the windows, `banked`, `expires_at_ms`, `at_limit`, `cooldown_until_ms` and the grants without their ids).

A member whose shape changed is a drift of that member alone: the windows are still recorded, and the command names the drift.

### Depletion policy with grants (CLD-AREQ10 as amended)

`choose_account(accounts, now_ms, policy)` (§ Depletion policy) gains three inputs per account and one setting:

- `grant_expires_at_ms`: when the account's soonest banked reset expires, from its banked-expiry row in `ah account-limits` (a row that counts at least one reset, with its expiry ahead);
- `running_sessions`: the account's sessions this device's registry holds as `running`, `waiting-approval` or `waiting-github`;
- `max_running`: `cloud.accounts.<label>.max-running`, else `cloud.launch.max-running-per-account` (default 4);
- `policy.drain_horizon_ms`: `cloud.launch.drain-horizon` (default `24h`).

The rules, in order: **usable** (a fresh passing preflight, not waiting on its limit); **under its cap** (`running_sessions < max_running`, else `AtCap`; a capped account's stale reading asks no refresh); **fresh readings**; **headroom**; **order**. An account is **draining a grant** when its soonest expiry is ahead and within the horizon. Such an account is ordered first, the soonest expiry first, and its floor is 0: it is drained into its limit, where CLD-AREQ17 can claim. The other accounts follow in the CLD-M3 order (the soonest `seven_day.resetsAt`, then the lower weekly and five-hour utilization, then the label). Because a launch counts as running on the account the policy chose, successive launches fill the expiring accounts up to their caps and then spill to the next account, so several accounts drain at once.

**Open:** the running count is this device's view of the registry. Two launch hosts each see their own launches until a watch pass updates the shared records; the overshoot is bounded as in § Records in the registry, "Cross-host overshoot".

### Claims (CLD-M11)

The claim lives in credentials (`ah_credentials::claude_reset_claim`) and is triggered only by `ah cloud`.

**The gate** (`claim_gate`, a pure function; the first failing condition is the recorded skip reason and nothing is sent):

| #   | Condition (CLD-AREQ17)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                | Skip reason       |
| --- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------- |
| 1   | cloud work is queued (the caller's queue depth is at least 1)                                                                                                                                                                                                                                                                                                                                                                                                                                                         | `no_queued_work`  |
| 2   | cloud sessions can be started (`ah_claude_cloud::preflight::can_start_sessions`): the account's newest preflight is at most 24 hours old and passed its `login`, `github` and `repo-access` checks, and some preflight of the account once passed the `canary`. Usage does not count here: at the weekly limit every preflight fails at the canary (429 `usage_limit_reached`) or at `headroom`, and that limit is what the claim clears (measured 2026-12-10: the 6-hour launch gate refused every at-limit account) | `cannot_launch`   |
| 3   | the account's weekly (`seven_day`) window is at its limit: `rejected`, or utilization at least 0.99 (the live claim script's threshold). Only the weekly window decides: a five-hour limit is never a reason to claim (operator, 2026-12-10)                                                                                                                                                                                                                                                                          | `not_at_limit`    |
| 4   | the weekly window would not reset by itself within 4 hours (its `resets_at` more than 4 hours away, or unknown)                                                                                                                                                                                                                                                                                                                                                                                                       | `resets_soon`     |
| 5   | a grant clears the weekly window and is claimable: resets left, `usable_now`, not paused, `ends_at` ahead                                                                                                                                                                                                                                                                                                                                                                                                             | `no_usable_grant` |

Of several claimable grants the one that expires first is claimed. The gate decides from a **claim-time reading** made just before (`ah cloud resets read`'s request), never from a stored one. `use_requires_limit` does not relax condition 3: the operator's rule requires the limit for every claim.

**The claim log.** Table `claude_reset_claims` (migration `20261210160000_claude_reset_claims`, both backends; served by no route): one row per claim with the `request_id`, account, grant id, kind and expiry, trigger (`launcher`, `supervisor`, `operator`), queue depth, the limited window and its natural reset, the host, the state, the number of sends and the answer (`result`, `reason`, `resets_left`, `cleared`, a one-line `detail`). A partial unique index admits one `open` or `unknown` claim per account.

**The state machine** (the `pool_claim.rs` pattern):

1. **Reserve.** A row with a fresh v4 UUID as `request_id` is committed as `open` before anything is sent. An account with an `open` claim is refused `claim_already_open`; one with an `unknown` claim is refused `account_frozen`.
2. **Send.** Through the route, at most 3 times, 5 seconds apart, always with the same id; a send is retried only when its outcome is unknown, and the provider answers a replayed id `already_used`. On the web route the usage runtime's `resetsClaim()` sends the usage page's own claim from inside the account's page; a failure before the page reached the `POST` (the profile held, the browser not started, the page not loaded, signed out, the organization not found) is a refusal (nothing sent), and any other failure of the page script is an unknown outcome. On the bearer route the login's holder sends it under the held-login lock (`ah_credentials::claude_full_login::lock_cloud_login`: the lock CLD-M6's materialization and refresh of the held login hold; for a login only the operator's config dir holds, the lock of its `.credentials.json`).
3. **Settle.** A known `result` settles the row with the answer. An HTTP refusal (a 4xx other than 408 and 429, or a send that never left the host) settles it as `refused`: nothing was spent. A timeout, transport error, 408, 429 or 5xx is unknown; when every send is unknown, or an answer carries a `result` the bundle does not know, the row becomes `unknown` and the account is **frozen**: no claim of it until `ah cloud resets clear --account A --detail "<what the operator found>"`.

**Audit.** Each step is an event on the tracing target `ah_audit::claude_reset_claim`: `reset_claim_skipped` (with the skip reason), `reset_claim_submitted`, `reset_claim_outcome`, `reset_claim_unknown`, `reset_claim_frozen`, `reset_claim_cleared`. Events name the account, the grant's kind and expiry, the trigger, the queue depth, the window and its natural reset, and the first 8 characters of the request id. No token, body or provider text is logged.

**Triggers.**

- `ah cloud launch --account auto`: when the policy answers `NoneUsable` and an account is excluded as waiting on its limit, the launcher runs the claim (trigger `launcher`, queue depth `--queue-depth`, default 1, this launch included) for each such account, then asks the policy once more. A claim answered `reset` is followed by a fresh reading of the account, so the cleared window is what the policy sees at the next ask.
- `ah cloud resets claim-due --queued N` (trigger `supervisor`): the same decision for every configured account; CLD-M12's supervisor runs it with its queue's depth.
- `ah cloud resets claim --account A --queued N` (trigger `operator`): one account. `--dry-run` prints the gate's decision and sends nothing.

`ah cloud resets log [--account A] [--limit N]` prints the claim log. **Open:** the daily report of resets that expired unused (CLD-AREQ17's observation) needs the skipped decisions kept, not only logged; CLD-M12's supervisor owns it.

**Exit codes added.** 15 `reset_not_claimed` (the gate or the log refused the claim, or the provider answered something other than `reset` or `already_used`); 16 `reset_claim_unknown` (the claim's outcome is unknown and the account is now frozen).

## Cloud VM Specs, Quotas, Repo Adaptation, Multi-Repo & Config VCS (Verified 2026-12-14)

> **Last verified**: 2026-12-14. Supplements the `ah cloud` programmatic surface and `CLD-AREQ` specification above with a standardized subscription-comparison snapshot (matching [Cloud-Coding-Agents-Summary.md](Cloud-Coding-Agents-Summary.md)).

### Virtualized hardware specs

Anthropic provisions isolated, ephemeral Linux VMs per cloud session and does not offer user-selectable VM tiers. Observed/documented specs (not SLA-pinned):

| Resource                 | Typical / Observed Allocation (2026-12-14)                                                                                                                |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **OS & runtimes**        | **Ubuntu 24.04 LTS** (preinstalled Node.js 22, Python, Go, Rust, Java, Docker, PostgreSQL 16, Redis 7)                                                    |
| **CPU / RAM / Disk**     | **~4 vCPUs**, **~16 GB RAM**, **~30 GB disk**, no GPU                                                                                                     |
| **Setup script timeout** | **~5 minutes** (use parallel `&` + `wait` or offload to `SessionStart` hooks to stay within cap)                                                          |
| **Lifecycle & cache**    | Fresh clone per session; pauses after minutes idle; dependency/setup caches expire after **~7 days**; uncommitted non-git state is lost on VM reclamation |

### Limits & quota drawdown

- **No separate VM compute surcharge:** Cloud sessions draw from the **same unified Claude Pro / Max / Ultra / Team / Enterprise usage limits** (5-hour rolling and weekly windows; see banked resets under `CLD-M10`/`CLD-M11` above).
- **Indirect drawdown:** Running parallel cloud sessions or multi-repo autonomous loops burns the shared plan window proportionally faster than a single interactive local session.

### Repository adaptation, multi-repo & configuration version control

- **Multi-repository support:** Supported in cloud sessions (`claude.ai/code` and Claude desktop app expose a `+` multi-repo picker next to the repository selector under the prompt box; GitHub is native, and non-GitHub repos can be sent from CLI as local bundles via `CCR_FORCE_BUNDLE=1` without automated PR push).
- **Version-controlled in Git:** `CLAUDE.md`, `.claude/settings.json` (including `SessionStart` hooks), `.claude/skills/`, and in-repo scripts invoked by setup.
- **Web-UI / account-only (not in Git):** Named Cloud Environments, setup scripts, cloud env vars/secrets, outbound network access tiers (`None`, `Trusted` default, `Full`, `Custom` domain allowlists), scheduled cloud routines, and GitHub App repository bindings.
- **Agent Harbor WebUI gap-closing:** While `ah cloud` drives session listing, status, events, sending, approving, landing, and launching via `claude --cloud` + `/v1/code/sessions`, Agent Harbor's browser-automation modules (the Electron automation host (`electron-app/src/main/browser-automation/`), `electron-app/src/main/browser-automation/adapters/docs/Claude-Adapter.md`, `specs/Browser-Automation/`, `ah browser`, and `CLD-M15` above) close the remaining WebUI-only gaps (Cloud Environment setup scripts, network allowlists, secrets, GitHub connection repair `CLD-AREQ16`, and browser-only auth/approval flows).

## Related documents

- Milestones: [2026-11-19-Cloud-Sessions.milestones.org](../../milestones/2026-11-19-Cloud-Sessions.milestones.org)
- Evidence of the manual run (280 sessions, 31 batches): `~/ah/cloud-poc/` on m4 and `/tmp/cloud-batch*/` on macbook-2012; its gaps are the motivation for CLD-AREQ2 to CLD-AREQ11.
- [Credentials-Management.md](../Credentials-Management.md), [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md)
