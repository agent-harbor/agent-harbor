/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Onboarding wizard exports
 */

export { WizardStateManager } from './wizard-state';
export { WizardApiClient } from './wizard-api-client';
export {
  createWizardWindow,
  showWizard,
  closeWizard,
  shouldShowWizardOnLaunch,
  setupWizardIpcHandlers,
} from './wizard-window';

export type { WizardState, WizardStep, OnboardingStatus } from './wizard-state';
