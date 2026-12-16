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
