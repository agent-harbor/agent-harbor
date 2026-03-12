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

  // Metadata
  lastCheckTime?: string;
  platform: string;
}

export interface OnboardingStatus {
  onboarding_completed: boolean;
  platform: string;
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

  constructor() {
    // Store is now created lazily on first access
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

    // Calculate total steps (welcome + agent-setup + completion are always included)
    let totalSteps = 3; // welcome, agent-setup, completion
    if (needsDaemon) totalSteps++;
    if (needsFskit) totalSteps++;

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
        return 'completion';

      case 'completion':
        return null; // No more steps

      default:
        return null;
    }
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

      case 'completion':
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
