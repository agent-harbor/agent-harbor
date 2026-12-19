<!-- cspell:words CODEX -->

## Codex Browser Automation (Playwright)

### Purpose

Automate the Codex WebUI to initiate coding sessions for both local and cloud agent workflows using shared agent browser profiles. The automation supports the `cloud-codex` agent type and manages the reusable environments where cloud sessions run.

### Authoritative requirements

#### CODEX-AREQ1 Create reusable Codex Cloud environments

Agent Harbor's cloud automation must create and publish a reusable environment
in the selected Codex Cloud workspace using the requested settings. This lets
operators prepare new environments through Agent Harbor. The requirement is
satisfied when a new Codex Cloud session can select the created environment
and observe its published configuration.

#### CODEX-AREQ2 Modify reusable Codex Cloud environments

Agent Harbor's cloud automation must update and republish an existing
environment that the selected account can edit. This lets operators adjust a
reusable setup through Agent Harbor. The requirement is satisfied when a new
session using the same environment observes the requested change and settings
outside the edit retain their values.

### Environment management

The provider's environment settings include repository selection, installation
and startup setup, environment variables, and network access. Codex Cloud
applies published settings when a new task starts.
[Codex Cloud environment guide](https://learn.chatgpt.com/docs/environments/cloud-environments#reuse-and-update-saved-state)

### Environment operations

CODEX-AREQ1 and CODEX-AREQ2 are met over HTTPS, not through the web page.
The `chatgpt.com/codex` settings page writes environments through the same
API, so the page is not needed for them (operations verified on 2026-12-16,
`milestones/2026-12-14-Codex-Cloud-Environments.milestones.org` § CODEX-M1).

- **Host and login.** `https://codex-cloud-backend.chatgpt.com`, with the
  Codex CLI's ChatGPT login: `tokens.access_token` and `tokens.account_id`
  of `$CODEX_HOME/auth.json` (default `~/.codex/auth.json`), sent as
  `Authorization: Bearer`, `chatgpt-account-id` and `x-openai-product-sku:
codex`. Agent Harbor never refreshes this login: a refresh rotates the
  refresh token and revokes the copy the Codex CLI holds. An expired access
  token is refused before any request, naming the remedy (use the Codex CLI
  once, which refreshes its own login). The base URL can be overridden with
  `AH_CODEX_CLOUD_BASE_URL` for tests; an override must be `https`, or
  `http` to a loopback address.
- **Operations.** List: `GET /v1/environment-configs?scope=user|workspace`.
  Read: `GET /v1/environment-configs/{id}`. Create: `POST
/v1/environment-configs`. Edit: `PATCH /v1/environment-configs/{id}/draft`
  with `base_version_id` set to the current `version_id` and only the changed
  fields; the draft keeps every other setting. Publish: `POST
/v1/environment-configs/{id}/draft/approve` with `expected_revision` set to
  the draft's `revision`. Name, description and sharing are edited with
  `PATCH /v1/environment-configs/{id}` and need no publication.
  Delete: `DELETE /v1/environment-configs/{id}`. Only the live test uses
  it, to remove the configuration it created; no command exposes it.
- **Create publishes twice.** Codex lists a configuration for selection only
  from `version_revision` 2. Create therefore writes the configuration, then
  a draft carrying its repositories, then approves that draft, as the web app
  does. The result is selectable by `codex exec --cloud --env <id>`.
- **Settings.** Repositories (`repository_id` such as `github-<numeric id>`,
  `ref`, optional `mount_path`), install script, working directory, network
  policy (`disabled`, `unrestricted`, or `restricted` with allowed hosts) and
  sharing (`private` or `workspace`). Secrets and runtime requirements are
  not written yet.
- **Install script.** A published install script is stored but not run in
  threads started on the configuration. Codex runs setup only in the web
  app's onboarding thread, which this route does not drive.
  `ah cloud codex env create` and `update` print this caveat when they write
  an install script.
- **A pending draft blocks an update.** Codex keeps one draft per
  configuration, and an edit is made on top of it. When the configuration
  already holds a draft whose settings differ from the published version,
  `update` refuses and names the draft, so it never publishes someone else's
  unpublished edits along with its own.
- **Publication is confirmed.** After approve, the configuration is read
  again until `latest_ready_version_id` equals the published `version_id`
  (60 seconds at most). A `failed` status is reported as a failed
  publication; a timeout names the version still pending.
- **Partial create.** If create succeeds but the draft or approve after it
  fails, the error names the configuration id that was created, so the caller
  can finish it with `update` instead of creating a duplicate.
- **Conflicts.** A 409 ("draft revision or base version is stale") is
  reported as a conflict naming the configuration. The command does not
  retry, because another writer changed the environment in between.
- **CLI.** `ah cloud codex env list`, `show <id>`, `create` and `update <id>`
  take `--name`, `--description`, `--repository <id>=<ref>[:<mount path>]`
  (repeatable; on `update` it replaces the repository list),
  `--install-script-file <path>`, `--cwd <path>`, `--network
disabled|unrestricted|restricted`, `--allow-host <host>` (repeatable,
  with `restricted`), `--share private|workspace` and `--json`. On `update`
  an option left out keeps its value; on `create` it takes Codex's default
  (no repositories, `unrestricted`, `private`). Each command prints the configuration
  id, the published `version_revision` and `status`. Failures use `ah
cloud`'s exit statuses: 2 for usage and `invalid_base_url`, 3 for
  `login_missing` and `login_expired`, 4 for `not_found`, and 5 for anything
  else. The JSON error `code` (`conflict`, `pending_draft`,
  `created_not_published`, `publish_failed`, `publish_timeout`, …) names the
  case. `--codex-home <dir>` reads `<dir>/auth.json` instead of
  `$CODEX_HOME` or `~/.codex`.

### Behavior (happy path)

1. Determine ChatGPT username: accept optional `--chatgpt-username` (see CLI.md).
2. Discover profiles: list agent browser profiles whose `loginExpectations.origins` include `https://chatgpt.com`.
3. Filter by username: if `--chatgpt-username` is provided, restrict to profiles whose `loginExpectations.username` matches.
4. Select or create profile:
   - If one or more profiles match, choose the best candidate (prompt if multiple).
   - If none match, create a new profile named `chatgpt-<username>` when a username is provided, otherwise `chatgpt`.
5. Override behavior: if `--browser-profile` is provided, skip discovery/creation and use that profile name directly (create fresh if missing).
6. Ask the Electron automation host to start a Codex session for the selected profile:
   - Electron sets `userData` to `<profile>/browsers/chromium`.
   - A hidden automation window is created with `show: false`.
   - Playwright attaches to this window and drives navigation and interactions.
7. If the expected login is not present, automation raises a login request and parks ([Interactive-Login-Requests.md](../Interactive-Login-Requests.md)):
   - The user signs in on the request's surface, a real system Chromium, never in the automation window.
   - The session is carried into the automation profile and verified there; automation then resumes in the same hidden window.
   - A carry that fails leaves the request pending and automation parked.
8. Navigate to Codex, select workspace and branch, enter the task description, and press "Code":
   - Workspace comes from `--codex-workspace` or `config: codex-workspace` (see [Configuration.md](../Configuration.md)).
   - Branch comes from the `ah task --branch` value.
9. For cloud agents: integrate with `ah agent record` for session monitoring and `ah agent follow-cloud-task` for real-time progress tracking.
10. Record success and trigger completion notifications if enabled.

If the automation code fails to execute due to potential changes in the Codex WebUI. Report detailed diagnostic information for the user (e.g. which UI element you were trying to locate; Which selectors were used and what happened - the expected element was not found, more than one element was found, etc).

### Visibility and Login Flow

- Runs in a hidden Electron automation window by default:
  - When login is known good, the window remains hidden and automation proceeds without user intervention.
  - When login is unknown/expired or a login probe fails, the window stays hidden and automation waits on a login request (step 7).

### Configuration

Controlled via AH configuration (see `docs/cli-spec.md` and `docs/configuration.md`):

- Enable/disable automation for `ah task`.
- Select or override the agent browser profile name.
- Set default Codex workspace: `codex-workspace`.

### Notes

- Playwright selectors should prefer role/aria/test id attributes to resist UI text changes.
- Use stable navigation points inside Codex (workspace and branch selectors) and fail fast with helpful error messages when not found; optionally open DevTools in headful mode for investigation.
