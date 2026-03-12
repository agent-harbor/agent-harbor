# Onboarding Wizard (M30)

This directory contains the Electron GUI onboarding wizard implementation.

## Overview

The wizard provides a graphical multi-step onboarding experience for users who install Agent Harbor via DMG download or `brew install --cask`. It handles platform-specific setup (daemon, FSKit) in addition to agent configuration.

## Architecture

### Main Process (TypeScript)

- **wizard-state.ts** - Step management and persistence using electron-store
- **wizard-window.ts** - Creates dedicated wizard window and manages lifecycle
- **wizard-api-client.ts** - REST API client for M29 onboarding endpoints
- **index.ts** - Public exports

### Renderer Process (SolidJS)

Located in `src/renderer/onboarding/`:

- **app.tsx** - Main wizard application component
- **welcome-screen.tsx** - Welcome and introduction screen
- **system-setup-screen.tsx** - System setup (daemon + CLI symlink, macOS only)
- **fskit-activation-screen.tsx** - FSKit extension activation (macOS only)
- **agent-setup-screen.tsx** - Agent selection and credential import
- **completion-screen.tsx** - "You're all set" confirmation
- **index.html** - HTML container with embedded styles

## Wizard Flow

The wizard adapts based on platform and existing state:

| Step              | Platform | Condition                                      | Skippable |
| ----------------- | -------- | ---------------------------------------------- | --------- |
| 1. Welcome        | All      | Always shown                                   | No        |
| 2. System Setup   | macOS    | If daemon not installed OR CLI symlink missing | Yes       |
| 3. FSKit Activate | macOS    | If extension not activated                     | Yes       |
| 4. Agent Setup    | All      | Always shown                                   | No        |
| 5. Completion     | All      | Always shown                                   | No        |

## State Persistence

Wizard state is persisted in electron-store (`~/.config/Agent Harbor GUI/config.json`) under the `onboarding.wizard` key:

```json
{
  "onboarding": {
    "wizard": {
      "currentStep": "agent-setup",
      "totalSteps": 4,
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
- `POST /api/onboard/system-setup` - Install daemon/symlink
- `POST /api/onboard/select-tools` - Save agent selections
- `POST /api/onboard/import-credentials` - Import credentials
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
- `wizard:system-setup` - Perform system setup
- `wizard:fskit-activated` - Update FSKit activation status
- `wizard:save-agents` - Save agent selections
- `wizard:import-credentials` - Import credentials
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

E2E tests are located in `tests/e2e/onboarding-wizard.spec.ts`:

- Full wizard flow
- State persistence across restarts
- Skipping completed steps
- Validation (agent selection requirement)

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

- [User-Onboarding.md](../../../specs/Public/User-Onboarding.md) - Complete specification
- [Packaging.status.org](../../../specs/Public/Packaging.status.org) - M30 milestone
