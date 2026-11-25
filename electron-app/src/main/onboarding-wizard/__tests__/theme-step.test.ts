/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The GUI wizard's Theme step (specs/User-Onboarding.md § Step 3: Theme;
 * specs/Design-System/Themes.md THM-9): asked only while the account has no
 * theme this release knows, right after Connect Account, re-decided while it
 * is still ahead, and the theme the wizard is drawn in.
 */

import { expect, test } from '@playwright/test';

import {
  STEP_ORDER,
  asksTheme,
  nextStepIn,
  planWizardSteps,
  stepNumberIn,
  wizardTheme,
} from '../step-plan';
import type { OnboardingStatus, PlatformConnectionBody } from '../wizard-state';

function connection(signedIn: boolean): PlatformConnectionBody {
  return {
    signedIn,
    server: 'https://agent-harbor.com',
    deviceName: 'workstation',
    enrollmentState: signedIn ? 'connected' : 'none',
  };
}

function status(signedIn: boolean): OnboardingStatus {
  return {
    onboarding_completed: false,
    platform: 'linux',
    platformConnection: connection(signedIn),
    multiplexers: [],
    agents: [],
  };
}

test.describe('GUI wizard — Theme step', () => {
  test('sits right after Connect Account and before Run Modes', () => {
    const order = [...STEP_ORDER];
    expect(order.indexOf('theme')).toBe(order.indexOf('connect-account') + 1);
    expect(order.indexOf('theme')).toBeLessThan(order.indexOf('run-modes'));
  });

  test('is asked while the account has no theme this release knows', () => {
    expect(asksTheme(undefined)).toBe(true);
    expect(asksTheme('')).toBe(true);
    // A theme a newer release added: the step is asked, and a choice replaces it.
    expect(asksTheme('some-future-theme')).toBe(true);
    expect(asksTheme('fjord')).toBe(false);
    // `system` is a choice like any other (THM-8g).
    expect(asksTheme('system')).toBe(false);
  });

  test('a fresh signed-out run counts it as Step 3', () => {
    const plan = planWizardSteps(status(false), [], null, undefined);
    expect(plan.steps.slice(0, 3)).toEqual(['welcome', 'connect-account', 'theme']);
    expect(stepNumberIn(plan.steps, 'theme')).toBe(3);
    expect(nextStepIn(plan.steps, 'connect-account')).toBe('theme');
  });

  test("leaves it out when the account's theme was chosen on another surface", () => {
    const plan = planWizardSteps(status(true), [], null, 'daylight');
    expect(plan.steps).not.toContain('theme');
    expect(nextStepIn(plan.steps, 'welcome')).not.toBe('theme');
  });

  test('a sign-in that brings the account theme removes the step still ahead', () => {
    const fresh = planWizardSteps(status(false), [], null, undefined);
    expect(fresh.steps).toContain('theme');
    // Re-read on the connect step, after the sign-in: the account has a theme.
    const after = planWizardSteps(
      status(true),
      [],
      { steps: fresh.steps, askConnect: fresh.askConnect, currentStep: 'connect-account' },
      'nocturne',
    );
    expect(after.steps).not.toContain('theme');
    expect(stepNumberIn(after.steps, 'connect-account')).toBe(2);
  });

  test('a passed Theme step keeps its number once the account has the choice', () => {
    const fresh = planWizardSteps(status(false), [], null, undefined);
    const later = planWizardSteps(
      status(false),
      [],
      { steps: fresh.steps, askConnect: fresh.askConnect, currentStep: 'agent-setup' },
      'fjord',
    );
    expect(stepNumberIn(later.steps, 'theme')).toBe(3);
  });

  test("the wizard is drawn in the run's choice, else the account's, else system", () => {
    expect(wizardTheme('onyx', 'fjord')).toBe('onyx');
    expect(wizardTheme(undefined, 'fjord')).toBe('fjord');
    expect(wizardTheme(undefined, 'some-future-theme')).toBe('system');
    expect(wizardTheme(undefined, undefined)).toBe('system');
  });
});
