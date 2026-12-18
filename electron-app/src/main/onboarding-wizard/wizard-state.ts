/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Wizard state management with electron-store persistence
 *
 * Manages step transitions, progress tracking, and state persistence across app restarts.
 */

import Store from 'electron-store';
import { nextStepIn, planWizardSteps, previousStepIn, stepNumberIn } from './step-plan';

/**
 * The wizard's steps. They run in `STEP_ORDER` (`step-plan.ts`): login-first,
 * so the account's vault is pulled before anything asks about agent or
 * browser credentials (User-Onboarding.md § GUI Onboarding, "Wizard Flow").
 */
export type WizardStep =
  | 'welcome'
  | 'connect-account'
  | 'theme'
  | 'run-modes'
  | 'system-setup'
  | 'fskit-activation'
  | 'agent-setup'
  | 'browser-migration'
  | 'completion';

export interface WizardState {
  currentStep: WizardStep;
  /**
   * The steps this run takes, in order. The one source of "Step X of Y": the
   * main process navigates by it and the renderer's header numbers by it.
   */
  steps: WizardStep[];
  /** `steps.length`, kept for readers of the persisted state. */
  totalSteps: number;
  /**
   * Whether this run asks the connect step, decided when the run starts and
   * carried, so the step keeps its number after its own sign-in.
   */
  askConnect: boolean;
  completed: boolean;
  completedAt?: string;

  // System setup state (macOS only)
  daemonInstallAttempted: boolean;
  daemonInstallSucceeded: boolean;
  cliSymlinkAttempted: boolean;
  cliSymlinkSucceeded: boolean;

  // FSKit state (macOS only)
  fskitActivationAttempted: boolean;
  fskitActivated: boolean;

  // Agent configuration state
  selectedAgents: string[];
  selectedMultiplexer?: string;
  agentSetupComplete: boolean;

  // Advanced settings — third-party session import (defaults to "Import all")
  sessionImport?: SessionImportState;

  // Fleet-Connect M6 — connect-account step.
  /// Whether the user has been through the sign-in step at all.
  signInAttempted: boolean;
  signedIn: boolean;
  /// Set when the user chose to skip. Distinct from `!signedIn`, which is also
  /// true for someone who tried and failed: only a skip suppresses the step on
  /// the next run.
  signInSkipped: boolean;
  /** The post-sign-in vault pull ran and materialized what it pulled. */
  vaultSynced: boolean;
  /** Onboarding agent ids the pull materialized. */
  syncedAgents: string[];
  /** AI services with a session in a materialized browser profile. */
  syncedServices: string[];

  // Theme step (User-Onboarding.md § Step 3: Theme; Themes.md THM-9).
  /** The theme chosen in this run (`system` or a theme id), once chosen. */
  themeSetting?: string;
  /**
   * The account's `theme` as the hub reported it when the state was last
   * read (`GET /api/v1/user/preferences`); absent when unset or unknown.
   */
  accountTheme?: string;

  // Fleet-Connect M6 — run-modes step.
  autostartEnabled: boolean;
  acceptRemoteTasksEnabled: boolean;
  /**
   * Whether each toggle can be acted on at all.
   *
   * Kept on the state rather than re-read from the status on every hop,
   * because a sign-in DURING the run changes it: the step planner has to see
   * the availability as of now, not as of the probe that ran before the wizard
   * opened.
   */
  autostartAvailable: boolean;
  acceptRemoteTasksAvailable: boolean;

  // Metadata
  lastCheckTime?: string;
  platform: string;
}

/// One resident mode, as `GET /api/onboard/status` and `POST /api/onboard/modes`
/// report it.
export interface ModeStatusBody {
  enabled: boolean;
  /** False when the toggle must render disabled rather than be hidden. */
  available: boolean;
  /** Why it is disabled, already phrased for a human. */
  reason?: string;
}

export interface ResidentModesBody {
  autostart: ModeStatusBody;
  acceptRemoteTasks: ModeStatusBody;
  quickLaunchShortcuts: ModeStatusBody;
  alwaysOnVoice: ModeStatusBody;
}

/**
 * Whether this machine is signed in and what fleet it connects to.
 *
 * Deliberately carries no executor id, bootstrap token or transport URL: M6's
 * anti-requirement is that no enrollment implementation detail reaches the
 * wizard, and the way to enforce that is for the type the wizard reads to have
 * nowhere to put one.
 */
export interface PlatformConnectionBody {
  signedIn: boolean;
  server: string;
  account?: string;
  deviceName: string;
  enrollmentState: 'connected' | 'connecting' | 'offline' | 'denied' | 'none';
  fleetSize?: number;
  reason?: string;
  /** The one sentence the completion screen shows, when there is one. */
  summary?: string;
  /**
   * What the post-sign-in vault pull brought onto this machine. Absent until
   * that pull finishes, so a `signedIn` status without it is still syncing.
   */
  vaultSync?: VaultSyncBody;
}

/** The post-sign-in vault pull, as `platformConnection.vaultSync` reports it. */
export interface VaultSyncBody {
  /** The pull and the materialization both ran. */
  synced: boolean;
  syncedAgents: string[];
  syncedBrowserProfiles: string[];
  syncedServices: string[];
  /** Why the sync was incomplete. Never fatal: sign-in still succeeded. */
  error?: string;
}

/** What `POST /api/onboard/sign-in` answers while the grant is pending. */
export interface SignInPromptBody {
  verificationUri?: string;
  verificationUriComplete?: string;
  userCode?: string;
}

/** How an agent's credential was satisfied (`CredentialSource` in ah-core). */
export type CredentialSource = 'vault-synced' | 'local-registry' | 'system-importable' | 'none';

/** One agent as `GET /api/onboard/status` reports it. */
export interface AgentStatusBody {
  name: string;
  installed: boolean;
  authenticated: boolean;
  /** Agent Harbor already holds the credential (vault or registry). */
  already_synced?: boolean;
  credential_source?: CredentialSource;
  config_path?: string;
}

/** One AI service's session in a local browser profile. */
export interface BrowserServiceBody {
  service: string;
  has_cookies: boolean;
  /** The managed profile already holds a session for it (e.g. vault-synced). */
  already_synced: boolean;
}

/** One local browser profile, as `GET /api/onboard/browser-profiles` reports it. */
export interface BrowserProfileBody {
  browser_name: string;
  profile_name: string;
  profile_path: string;
  services: BrowserServiceBody[];
}

/** Persisted third-party session import preference from onboarding Advanced settings. */
export interface SessionImportState {
  enabled: boolean;
  agents: string[];
}

export interface OnboardingSessionImportStatus {
  enabled: boolean;
  agents: string[];
  supported_agents?: Array<{ id: string; display_name: string }>;
}

export interface OnboardingStatus {
  onboarding_completed: boolean;
  platform: string;
  /** Fleet-Connect M6. Absent when the server has no onboarding backend. */
  platformConnection?: PlatformConnectionBody;
  /** Fleet-Connect M6. Absent for the same reason. */
  modes?: ResidentModesBody;
  /** Third-party session import catalog & saved preference (Advanced settings). */
  session_import?: OnboardingSessionImportStatus;
  daemon?: {
    installed: boolean;
    running: boolean;
    plist_path: string;
    socket_path: string;
  };
  cli_symlink?: {
    exists: boolean;
    path: string;
    target?: string;
  };
  fskit_extension?: {
    activated: boolean;
    bundle_id: string;
  };
  multiplexers: Array<{
    name: string;
    path: string;
    version?: string;
  }>;
  agents: AgentStatusBody[];
  current_config?: {
    multiplexer?: string;
    agents: string[];
  };
}

const WIZARD_STATE_KEY = 'onboarding.wizard';

export class WizardStateManager {
  private _store: Store | null = null;

  private get store(): Store {
    if (!this._store) {
      this._store = new Store({
        name: 'agent-harbor-gui',
      });
    }
    return this._store;
  }

  /**
   * Initialize (or refresh) wizard state from the system status.
   *
   * Called when the wizard opens and again whenever a screen refreshes — most
   * importantly after the connect step's sign-in, whose vault pull changes
   * which later steps have anything to ask. The step plan is recomputed and
   * folded into the run's (`planWizardSteps`), so only steps still ahead of
   * the current one appear or disappear.
   */
  async initialize(
    status: OnboardingStatus,
    browserProfiles: BrowserProfileBody[] = [],
    accountTheme?: string,
  ): Promise<WizardState> {
    const platform = status.platform;
    let existingState = this.getState();

    // If wizard was already completed, return completed state
    if (existingState?.completed) {
      return existingState;
    }

    // Only reset if there's NO existing state at all (true first launch)
    // If there's existing state with progress, preserve it for resumption
    if (!status.current_config && !status.onboarding_completed && !existingState) {
      this.reset();
      existingState = null;
    }

    const currentStep: WizardStep = existingState?.currentStep ?? 'welcome';
    const { steps, askConnect } = planWizardSteps(
      status,
      browserProfiles,
      existingState
        ? {
            steps: existingState.steps,
            askConnect: existingState.askConnect,
            currentStep,
            signInSkipped: existingState.signInSkipped,
          }
        : null,
      accountTheme,
    );
    const vaultSync = status.platformConnection?.vaultSync;

    const initialState: WizardState = {
      currentStep,
      steps,
      totalSteps: steps.length,
      askConnect,
      completed: false,
      daemonInstallAttempted: existingState?.daemonInstallAttempted || false,
      daemonInstallSucceeded: status.daemon?.installed || false,
      cliSymlinkAttempted: existingState?.cliSymlinkAttempted || false,
      cliSymlinkSucceeded: status.cli_symlink?.exists || false,
      fskitActivationAttempted: existingState?.fskitActivationAttempted || false,
      fskitActivated: status.fskit_extension?.activated || false,
      selectedAgents: existingState?.agentSetupComplete
        ? existingState.selectedAgents
        : status.current_config?.agents || [],
      selectedMultiplexer: existingState?.selectedMultiplexer ?? status.current_config?.multiplexer,
      agentSetupComplete: existingState?.agentSetupComplete || false,
      signInAttempted: existingState?.signInAttempted || false,
      signedIn: status.platformConnection?.signedIn || false,
      signInSkipped: existingState?.signInSkipped || false,
      vaultSynced: vaultSync?.synced ?? existingState?.vaultSynced ?? false,
      syncedAgents: vaultSync?.syncedAgents ?? existingState?.syncedAgents ?? [],
      syncedServices: vaultSync?.syncedServices ?? existingState?.syncedServices ?? [],
      // Both toggles default ON, and an unavailable mode is never defaulted on
      // because it cannot be acted on.
      autostartEnabled:
        existingState?.autostartEnabled ?? status.modes?.autostart.available ?? false,
      acceptRemoteTasksEnabled:
        existingState?.acceptRemoteTasksEnabled ??
        status.modes?.acceptRemoteTasks.available ??
        false,
      autostartAvailable: status.modes?.autostart.available ?? false,
      acceptRemoteTasksAvailable: status.modes?.acceptRemoteTasks.available ?? false,
      ...(existingState?.themeSetting ? { themeSetting: existingState.themeSetting } : {}),
      ...(accountTheme ? { accountTheme } : {}),
      ...(existingState?.sessionImport
        ? { sessionImport: existingState.sessionImport }
        : status.session_import
          ? {
              sessionImport: {
                enabled: status.session_import.enabled,
                agents: [...status.session_import.agents],
              },
            }
          : {}),
      platform,
      lastCheckTime: new Date().toISOString(),
    };

    this.saveState(initialState);
    return initialState;
  }

  /**
   * Get current wizard state
   */
  getState(): WizardState | null {
    // Try .get() first (for normal operation after initialization)
    let state = this.store.get(WIZARD_STATE_KEY) as WizardState | null | undefined;

    // If get() returns undefined, try direct access (for pre-existing files)
    // This handles the case where the JSON file was created before Store was instantiated
    if (state === undefined) {
      state = (this.store.store as any)[WIZARD_STATE_KEY] as WizardState | null | undefined;
    }

    return state ?? null;
  }

  /**
   * Save wizard state
   */
  saveState(state: WizardState): void {
    this.store.set(WIZARD_STATE_KEY, state);
  }

  /**
   * Update specific fields in wizard state
   */
  updateState(updates: Partial<WizardState>): void {
    const currentState = this.getState();
    if (!currentState) {
      throw new Error('Cannot update state: wizard not initialized');
    }

    const newState = { ...currentState, ...updates };
    this.saveState(newState);
  }

  /** The step after `currentStep` in this run's plan, or `null` after the last. */
  getNextStep(currentStep: WizardStep, state: WizardState): WizardStep | null {
    return nextStepIn(state.steps ?? [], currentStep);
  }

  /**
   * The step before `currentStep`, or `null` on the first. A connect step
   * whose sign-in succeeded is passed over (see `previousStepIn`).
   */
  getPreviousStep(currentStep: WizardStep, state: WizardState): WizardStep | null {
    return previousStepIn(state.steps ?? [], currentStep, state.signedIn);
  }

  /** The 1-based number "Step X of Y" shows for `currentStep`. */
  getCurrentStepNumber(currentStep: WizardStep, state: WizardState): number {
    return stepNumberIn(state.steps ?? [], currentStep);
  }

  /**
   * Mark wizard as completed
   */
  markComplete(): void {
    const state = this.getState();
    if (!state) return;

    this.updateState({
      completed: true,
      completedAt: new Date().toISOString(),
      currentStep: 'completion',
    });
  }

  /**
   * Reset wizard state (for re-running)
   */
  reset(): void {
    this.store.delete(WIZARD_STATE_KEY);
  }

  /**
   * Check if wizard should be shown on app launch
   */
  shouldShowWizard(status: OnboardingStatus): boolean {
    console.log('[wizard-state] shouldShowWizard called with status:', {
      onboarding_completed: status.onboarding_completed,
      has_current_config: !!status.current_config,
      agents: status.current_config?.agents || [],
    });

    const state = this.getState();

    // If we have local state showing completion, trust that
    if (state?.completed) {
      console.log('[wizard-state] Local state shows completed, returning false');
      return false;
    }

    // Primary check: use the API status to determine if onboarding is complete
    // The onboarding_completed flag is the source of truth
    if (status.onboarding_completed) {
      console.log('[wizard-state] API says onboarding completed, returning false');
      return false;
    }

    // If API shows a config exists with agents, onboarding was likely completed
    // even if the completed flag isn't set
    if (status.current_config && status.current_config.agents.length > 0) {
      console.log('[wizard-state] API shows config with agents, returning false');
      return false;
    }

    // Show wizard if no config exists (first launch)
    console.log('[wizard-state] No completion indicators, returning true (show wizard)');
    return true;
  }
}
