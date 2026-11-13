# Onboarding Wizard (M30)

This directory contains the Electron GUI onboarding wizard implementation.

## Overview

The wizard provides a graphical multi-step onboarding experience for users who install Agent Harbor via DMG download or `brew install --cask`. It handles platform-specific setup (daemon, FSKit) in addition to agent configuration.

## Architecture

### Main Process (TypeScript)

- **wizard-state.ts** - Step management and persistence using electron-store
- **step-plan.ts** - The login-first step plan, navigation and "Step X of Y" (pure, unit-tested)
- **fleet-steps.ts** - Connect and run-modes decisions (pure, unit-tested)
- **vault-sync-steps.ts** - Vault-sync wording, sign-in polling, agent badges and pre-selection, browser offers (pure, unit-tested)
- **wizard-window.ts** - Creates dedicated wizard window and manages lifecycle
- **wizard-api-client.ts** - REST API client for M29 onboarding endpoints
- **index.ts** - Public exports

### Renderer Process (SolidJS)

Located in `src/renderer/onboarding/`:

- **app.tsx** - Main wizard application component
- **welcome-screen.tsx** - Welcome and introduction screen
- **connect-account-screen.tsx** - Sign in, then wait for the vault pull and report it
- **run-modes-screen.tsx** - Autostart and accept-remote-tasks toggles
- **system-setup-screen.tsx** - System setup (daemon + CLI symlink, macOS only)
- **fskit-activation-screen.tsx** - FSKit extension activation (macOS only)
- **agent-setup-screen.tsx** - Agent selection; vault badges, import and authenticate
- **browser-migration-screen.tsx** - Migrate the browser sessions the vault does not hold
- **completion-screen.tsx** - "You're all set" confirmation
- **index.html** - HTML container with embedded styles

## Wizard Flow

Login-first, as `ah onboard`: signing in pulls the account's vault before any
step asks about agent or browser credentials. `step-plan.ts` decides the plan;
only steps still ahead of the current one are re-decided when the status is
re-read (after the sign-in, for example), so a step keeps its number once
reached. The authoritative table is in `specs/User-Onboarding.md` § GUI
Onboarding.

| Step                        | Platform | Condition                                                       |
| --------------------------- | -------- | --------------------------------------------------------------- |
| 1. Welcome                  | All      | Always shown                                                    |
| 2. Connect Account & Sync   | All      | Signed out, no recorded skip, and the server reports connection |
| 3. Run Modes                | All      | Either toggle can be acted on                                   |
| 4. System Setup             | macOS    | Daemon not installed OR CLI symlink missing                     |
| 5. FSKit Activate           | macOS    | Extension not activated                                         |
| 6. Agent Setup              | All      | Always shown                                                    |
| 7. Browser Cookie Migration | All      | A local AI session the vault does not already hold              |
| 8. Completion               | All      | Always shown                                                    |

## State Persistence

Wizard state is persisted in electron-store (`~/.config/Agent Harbor GUI/config.json`) under the `onboarding.wizard` key:

```json
{
  "onboarding": {
    "wizard": {
      "currentStep": "agent-setup",
      "steps": ["welcome", "connect-account", "run-modes", "agent-setup", "completion"],
      "totalSteps": 5,
      "askConnect": true,
      "signedIn": true,
      "vaultSynced": true,
      "syncedAgents": ["claude-code"],
      "completed": false,
      "daemonInstallSucceeded": true,
      "cliSymlinkSucceeded": true,
      "fskitActivated": false,
      "selectedAgents": ["codex"],
      "platform": "darwin"
    }
  }
}
```

## API Integration

The wizard calls REST API endpoints from M29:

- `GET /api/onboard/status` - Initialize wizard with system state
- `POST /api/onboard/sign-in`, `GET /api/onboard/sign-in/status` - Sign in and poll for the vault pull
- `POST /api/onboard/modes` - Run-mode toggles
- `POST /api/onboard/system-setup` - Install daemon/symlink
- `POST /api/onboard/select-tools` - Save agent selections
- `POST /api/onboard/import-credentials` - Import credentials
- `POST /api/onboard/reauth-provider` - Authenticate an agent through its provider's web login
- `GET /api/onboard/browser-profiles`, `POST /api/onboard/migrate-cookies` - Browser session migration
- `POST /api/onboard/complete` - Mark onboarding complete

## Messaging Alignment

The wizard uses EXACT text from `crates/ah-cli/src/onboard/wizard.rs`:

- "Choose a terminal multiplexer"
- "Select the multiplexer to use with Agent Harbor."
- "Set up your coding agents"
- "Select one or more agents to use with Agent Harbor."
- "You are all set! ✅"

## IPC Handlers

The following IPC channels are exposed via preload:

- `wizard:get-state` - Get initial wizard state
- `wizard:next-step` - Navigate to next step
- `wizard:previous-step` - Navigate to previous step
- `wizard:sign-in`, `wizard:sign-in-status`, `wizard:skip-sign-in` - Connect step
- `wizard:set-mode` - Run-modes step
- `wizard:system-setup` - Perform system setup
- `wizard:fskit-activated` - Update FSKit activation status
- `wizard:save-agents` - Save agent selections
- `wizard:import-credentials` - Import credentials
- `wizard:reauth-provider` - Authenticate an agent
- `wizard:migrate-cookies` - Migrate browser sessions
- `wizard:complete` - Mark wizard as complete
- `wizard:close` - Close wizard window

## Triggering the Wizard

### Automatic (First Launch)

The wizard is automatically shown on first launch from `/Applications` if:

1. No user config exists (`~/.config/agent-harbor/config.toml`)
2. Onboarding not marked complete in electron-store

See `src/main/index.ts` for implementation.

### Manual Trigger

Users can manually trigger the wizard via:

**Help → Run Setup Wizard**

This allows reconfiguration at any time.

## Testing

Unit tests (`unit` Playwright project) are in `__tests__/`; the login-first
plan and the vault-aware decisions are in `__tests__/login-first-wizard.test.ts`.

E2E tests are in `tests/e2e/`:

- `onboarding-wizard.spec.ts` - Full wizard flow, persistence, skipping, validation (mock server)
- `onboarding-fleet-connect.spec.ts` - Sign-in joins the fleet (real `ah server`)
- `onboarding-login-first.spec.ts` - First-use launch, sign-in with vault sync, synced agents
  pre-selected, completion persisted (real `ah server`)

Run tests:

```bash
npm test
```

## Development

### Prerequisites

- Node.js 18+
- npm 9+

### Install Dependencies

```bash
npm install
```

### Run Development Mode

```bash
npm run dev
```

### Build

```bash
npm run build
```

## Implementation Notes

1. **SolidJS** - The wizard uses SolidJS (NOT React) for renderer components
2. **No multiplexer selection** - GUI wizard doesn't ask for terminal multiplexer (GUI users don't use TUI dashboard)
3. **Platform-aware** - macOS-specific steps are hidden on Linux/Windows
4. **Resumable** - Wizard state persists across app restarts
5. **Smart skipping** - Already-completed steps are automatically skipped

## Related Specifications

- [User-Onboarding.md](../../../specs/User-Onboarding.md) - Complete specification
- [Packaging.status.org](../../../specs/Packaging.status.org) - M30 milestone
