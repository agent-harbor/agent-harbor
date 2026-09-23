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

export type WizardStep =
  | 'welcome'
  | 'system-setup'
  | 'fskit-activation'
  | 'agent-setup'
  // Fleet-Connect M6: the two remaining decisions, in the order the TUI wizard
  // asks them — connect first, because whether this machine is signed in is
  // what decides if the second step's remote-tasks toggle can be used at all.
  | 'connect-account'
  | 'run-modes'
  | 'completion';

export interface WizardState {
  currentStep: WizardStep;
  totalSteps: number;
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

  // Fleet-Connect M6 — connect-account step.
  /// Whether the user has been through the sign-in step at all.
  signInAttempted: boolean;
  signedIn: boolean;
  /// Set when the user chose to skip. Distinct from `!signedIn`, which is also
  /// true for someone who tried and failed: only a skip suppresses the step on
  /// the next run.
  signInSkipped: boolean;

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
}

export interface OnboardingStatus {
  onboarding_completed: boolean;
  platform: string;
  /** Fleet-Connect M6. Absent when the server has no onboarding backend. */
  platformConnection?: PlatformConnectionBody;
  /** Fleet-Connect M6. Absent for the same reason. */
  modes?: ResidentModesBody;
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
  agents: Array<{
    name: string;
    installed: boolean;
    authenticated: boolean;
    config_path?: string;
  }>;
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
   * Initialize wizard state from system status
   */
  async initialize(status: OnboardingStatus): Promise<WizardState> {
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

    // Calculate which steps are needed
    const needsDaemon =
      platform === 'darwin' && (!status.daemon?.installed || !status.cli_symlink?.exists);
    const needsFskit = platform === 'darwin' && !status.fskit_extension?.activated;

    // Fleet-Connect M6: the two remaining decisions, included on the same terms
    // as the TUI wizard's. Connect is skipped for a machine already signed in
    // or one whose owner declined before — asking again is the nag the recorded
    // skip exists to prevent. Run-modes is skipped only when BOTH of its
    // toggles would be unavailable, never because one of them is.
    const needsConnect = !status.platformConnection?.signedIn && !existingState?.signInSkipped;
    const needsRunModes =
      (status.modes?.autostart.available ?? false) ||
      (status.modes?.acceptRemoteTasks.available ?? false);

    // Calculate total steps (welcome + agent-setup + completion are always included)
    let totalSteps = 3; // welcome, agent-setup, completion
    if (needsDaemon) totalSteps++;
    if (needsFskit) totalSteps++;
    if (needsConnect) totalSteps++;
    if (needsRunModes) totalSteps++;

    // Determine starting step
    let currentStep: WizardStep = 'welcome';
    if (existingState && !existingState.completed) {
      currentStep = existingState.currentStep;
    }

    const initialState: WizardState = {
      currentStep,
      totalSteps,
      completed: false,
      daemonInstallAttempted: existingState?.daemonInstallAttempted || false,
      daemonInstallSucceeded: status.daemon?.installed || false,
      cliSymlinkAttempted: existingState?.cliSymlinkAttempted || false,
      cliSymlinkSucceeded: status.cli_symlink?.exists || false,
      fskitActivationAttempted: existingState?.fskitActivationAttempted || false,
      fskitActivated: status.fskit_extension?.activated || false,
      selectedAgents: status.current_config?.agents || [],
      selectedMultiplexer: status.current_config?.multiplexer,
      agentSetupComplete: false,
      signInAttempted: existingState?.signInAttempted || false,
      signedIn: status.platformConnection?.signedIn || false,
      signInSkipped: existingState?.signInSkipped || false,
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

  /**
   * Get next step based on current state and platform
   */
  getNextStep(currentStep: WizardStep, state: WizardState): WizardStep | null {
    const { platform, daemonInstallSucceeded, cliSymlinkSucceeded, fskitActivated } = state;

    switch (currentStep) {
      case 'welcome':
        // After welcome, check if system setup is needed (macOS only)
        if (platform === 'darwin' && (!daemonInstallSucceeded || !cliSymlinkSucceeded)) {
          return 'system-setup';
        }
        // Check if FSKit activation is needed (macOS only)
        if (platform === 'darwin' && !fskitActivated) {
          return 'fskit-activation';
        }
        // Otherwise go to agent setup
        return 'agent-setup';

      case 'system-setup':
        // After system setup, check if FSKit activation is needed
        if (platform === 'darwin' && !fskitActivated) {
          return 'fskit-activation';
        }
        return 'agent-setup';

      case 'fskit-activation':
        return 'agent-setup';

      case 'agent-setup':
        return this.firstFleetStep(state) ?? 'completion';

      case 'connect-account':
        // Whether the run-modes step follows is re-decided here rather than
        // read off the plan: the user may have just signed in, which is
        // exactly what makes the remote-tasks toggle usable.
        return this.needsRunModes(state) ? 'run-modes' : 'completion';

      case 'run-modes':
        return 'completion';

      case 'completion':
        return null; // No more steps

      default:
        return null;
    }
  }

  /**
   * Whether this machine still has a sign-in question to answer.
   *
   * A machine that is signed in has nothing to ask, and one whose owner
   * already declined must not be asked again — that is the nag the recorded
   * skip exists to prevent.
   */
  private needsConnect(state: WizardState): boolean {
    return !state.signedIn && !state.signInSkipped;
  }

  /**
   * Whether the run-modes step has anything to ask about.
   *
   * Skipped only when BOTH toggles would be unavailable, never because one of
   * them is: a single disabled toggle still renders, with its reason.
   */
  private needsRunModes(state: WizardState): boolean {
    return state.autostartAvailable || state.acceptRemoteTasksAvailable;
  }

  /** The first fleet step that runs, if any. */
  private firstFleetStep(state: WizardState): WizardStep | null {
    if (this.needsConnect(state)) return 'connect-account';
    if (this.needsRunModes(state)) return 'run-modes';
    return null;
  }

  /**
   * Get previous step
   */
  getPreviousStep(currentStep: WizardStep, state: WizardState): WizardStep | null {
    const { platform, daemonInstallSucceeded, cliSymlinkSucceeded, fskitActivated } = state;

    switch (currentStep) {
      case 'welcome':
        return null; // First step

      case 'system-setup':
        return 'welcome';

      case 'fskit-activation':
        // Go back to system-setup if it was shown
        if (platform === 'darwin' && (!daemonInstallSucceeded || !cliSymlinkSucceeded)) {
          return 'system-setup';
        }
        return 'welcome';

      case 'agent-setup':
        // Go back to FSKit if it was shown
        if (platform === 'darwin' && !fskitActivated) {
          return 'fskit-activation';
        }
        // Go back to system-setup if it was shown
        if (platform === 'darwin' && (!daemonInstallSucceeded || !cliSymlinkSucceeded)) {
          return 'system-setup';
        }
        return 'welcome';

      case 'connect-account':
        return 'agent-setup';

      case 'run-modes':
        return this.needsConnect(state) ? 'connect-account' : 'agent-setup';

      case 'completion':
        if (this.needsRunModes(state)) return 'run-modes';
        if (this.needsConnect(state)) return 'connect-account';
        return 'agent-setup';

      default:
        return null;
    }
  }

  /**
   * Calculate current step number for display (1-indexed)
   */
  getCurrentStepNumber(currentStep: WizardStep, state: WizardState): number {
    let stepNumber = 1;

    // Welcome is always step 1
    if (currentStep === 'welcome') return 1;
    stepNumber++;

    // System setup (macOS only, if needed)
    const needsSystemSetup =
      state.platform === 'darwin' && (!state.daemonInstallSucceeded || !state.cliSymlinkSucceeded);
    if (needsSystemSetup) {
      if (currentStep === 'system-setup') return stepNumber;
      stepNumber++;
    }

    // FSKit activation (macOS only, if needed)
    const needsFskit = state.platform === 'darwin' && !state.fskitActivated;
    if (needsFskit) {
      if (currentStep === 'fskit-activation') return stepNumber;
      stepNumber++;
    }

    // Agent setup
    if (currentStep === 'agent-setup') return stepNumber;
    stepNumber++;

    // Completion
    if (currentStep === 'completion') return stepNumber;

    return stepNumber;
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
