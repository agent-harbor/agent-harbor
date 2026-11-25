/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The GUI wizard's step plan: which steps run, in what order, and what
 * "Step X of Y" says about each of them (User-Onboarding.md § GUI Onboarding,
 * "Wizard Flow" and "Progress Indicator").
 *
 * Kept free of `electron-store` and of the DOM for the reason `fleet-steps.ts`
 * gives: this is the part that can be wrong, and the `unit` Playwright project
 * runs it under plain Node. `WizardStateManager` persists what these functions
 * compute and asks them every navigation question, and the renderer's header
 * reads the same persisted plan, so the step number and the step count can
 * never be worked out two different ways again.
 *
 * The order is login-first, as the TUI wizard's (`StepPlan::compute` in
 * `crates/ah-cli/src/onboard/wizard.rs`): signing in pulls the account's vault
 * before anything asks about agent credentials or browser cookies, so what the
 * vault already holds is never asked about.
 */

import { isThemeId } from '@agent-harbor/webui-shared/lib/themes';

import type { BrowserProfileBody, OnboardingStatus, WizardState, WizardStep } from './wizard-state';
import { runModesStepHasAQuestion } from './fleet-steps';
import { hasUnsyncedBrowserServices } from './vault-sync-steps';

/** Every step the GUI wizard knows, in the order it runs them. */
export const STEP_ORDER: readonly WizardStep[] = [
  'welcome',
  'connect-account',
  'theme',
  'run-modes',
  'system-setup',
  'fskit-activation',
  'agent-setup',
  'browser-migration',
  'completion',
];

/** The answers that decide which optional steps run. */
export interface StepPlanInputs {
  /** Ask the connect step (see {@link asksConnect}). */
  askConnect: boolean;
  /** Ask the theme step (see {@link asksTheme}). */
  askTheme: boolean;
  /** At least one run-modes toggle can be acted on. */
  runModesHasAQuestion: boolean;
  /** macOS, and the daemon or the CLI symlink is missing. */
  needsSystemSetup: boolean;
  /** macOS, and the FSKit extension is not activated. */
  needsFskit: boolean;
  /** A local browser profile holds an AI session the vault does not. */
  hasUnsyncedBrowserServices: boolean;
}

/**
 * Whether this run asks the connect step at all.
 *
 * A machine already signed in has nothing to answer, and one whose owner
 * declined before must not be asked again. A status with no
 * `platformConnection` block comes from a server that has no onboarding
 * backend (its sign-in endpoints refuse) or could not resolve the connection.
 * The server leaves the block out precisely so that a wizard does not show a
 * sign-in step for a machine that may already be signed in (`get_status` in
 * `crates/ah-rest-server/src/handlers/onboard.rs`), so the step is not
 * offered.
 */
export function asksConnect(status: OnboardingStatus, signInSkipped: boolean): boolean {
  const connection = status.platformConnection;
  return connection !== undefined && !connection.signedIn && !signInSkipped;
}

/**
 * The account's theme as this release knows it: `system` or a theme id of
 * specs/Design-System/Themes.md THM-1, else `undefined` (unset, or a theme a
 * newer release added).
 */
export function knownAccountTheme(theme: string | undefined): string | undefined {
  return theme === 'system' || isThemeId(theme) ? theme : undefined;
}

/**
 * Whether this run asks the theme step (User-Onboarding.md § Step 3: Theme,
 * Themes.md THM-9d): only while the account has no theme this release knows.
 * `accountTheme` is the `theme` of `GET /api/v1/user/preferences`, `undefined`
 * when unset or when the hub could not say (no endpoint, not signed in): the
 * step is then asked.
 */
export function asksTheme(accountTheme: string | undefined): boolean {
  return knownAccountTheme(accountTheme) === undefined;
}

/**
 * The theme the wizard is drawn in before it renders a step: the run's own
 * choice, else the account's, else `system` (User-Onboarding.md § Step 3).
 */
export function wizardTheme(
  themeSetting: string | undefined,
  accountTheme: string | undefined,
): string {
  return knownAccountTheme(themeSetting) ?? knownAccountTheme(accountTheme) ?? 'system';
}

/** The steps that run for `inputs`, in run order. */
export function computeStepPlan(inputs: StepPlanInputs): WizardStep[] {
  const included: Record<WizardStep, boolean> = {
    welcome: true,
    'connect-account': inputs.askConnect,
    theme: inputs.askTheme,
    'run-modes': inputs.runModesHasAQuestion,
    'system-setup': inputs.needsSystemSetup,
    'fskit-activation': inputs.needsFskit,
    'agent-setup': true,
    'browser-migration': inputs.hasUnsyncedBrowserServices,
    completion: true,
  };
  return STEP_ORDER.filter(step => included[step]);
}

/** Where `step` sits in {@link STEP_ORDER}; `-1` for a name it does not know. */
function orderOf(step: WizardStep): number {
  return STEP_ORDER.indexOf(step);
}

/**
 * Fold a recomputed plan into the one the run already follows.
 *
 * Only the steps still AHEAD of `current` are re-decided. A step the user is on
 * or has passed keeps its place, so its number does not change under them: the
 * connect step stays Step 2 after its own sign-in, as the TUI's connect step
 * stays Step 1 (`ask_connect` is carried through every recompute there), and a
 * browser step the user is on does not vanish because its own migration
 * synced the services it offered. The current step is always kept, so the
 * header can always place it.
 */
export function mergeStepPlan(
  previous: readonly WizardStep[] | undefined,
  next: readonly WizardStep[],
  current: WizardStep,
): WizardStep[] {
  if (!previous) return [...next];
  const currentOrder = orderOf(current);
  return STEP_ORDER.filter(step => {
    if (step === current) return true;
    const settled = orderOf(step) < currentOrder;
    return settled ? previous.includes(step) : next.includes(step);
  });
}

/** The step after `current`, or `null` when `current` is the last. */
export function nextStepIn(plan: readonly WizardStep[], current: WizardStep): WizardStep | null {
  const currentOrder = orderOf(current);
  return plan.find(step => orderOf(step) > currentOrder) ?? null;
}

/**
 * The step before `current`, or `null` on the first.
 *
 * A connect step whose sign-in succeeded is passed over, as Backspace passes
 * over it in the TUI: going back to it would offer a sign-in that has already
 * happened. It keeps its number all the same.
 */
export function previousStepIn(
  plan: readonly WizardStep[],
  current: WizardStep,
  signedIn: boolean,
): WizardStep | null {
  const currentOrder = orderOf(current);
  const earlier = plan.filter(
    step => orderOf(step) < currentOrder && !(step === 'connect-account' && signedIn),
  );
  return earlier.length > 0 ? earlier[earlier.length - 1] : null;
}

/**
 * The 1-based number "Step X of Y" shows for `current`.
 *
 * A step missing from the plan (a resumed state written before a step was
 * added) is numbered where it would sit, never past the step count.
 */
export function stepNumberIn(plan: readonly WizardStep[], current: WizardStep): number {
  const at = plan.indexOf(current);
  if (at >= 0) return at + 1;
  const currentOrder = orderOf(current);
  const before = plan.filter(step => orderOf(step) < currentOrder).length;
  return Math.min(before + 1, Math.max(plan.length, 1));
}

/**
 * The plan-related part of the wizard state for `status`, folded into the run
 * `existing` describes (or a fresh run when there is none).
 *
 * `askConnect` is decided once per run and carried, like the TUI's: deciding
 * it again after the sign-in it asked for would remove the very step the user
 * is on.
 */
export function planWizardSteps(
  status: OnboardingStatus,
  browserProfiles: readonly BrowserProfileBody[],
  existing: Partial<
    Pick<WizardState, 'steps' | 'askConnect' | 'currentStep' | 'signInSkipped'>
  > | null,
  accountTheme?: string,
): { steps: WizardStep[]; askConnect: boolean } {
  const isMac = status.platform === 'darwin';
  const askConnect = existing?.askConnect ?? asksConnect(status, existing?.signInSkipped ?? false);
  const recomputed = computeStepPlan({
    askConnect,
    // Re-decided while still ahead, like every later step: a sign-in that
    // brought the account's theme removes it (mergeStepPlan).
    askTheme: asksTheme(accountTheme),
    runModesHasAQuestion: runModesStepHasAQuestion(status.modes),
    needsSystemSetup: isMac && (!status.daemon?.installed || !status.cli_symlink?.exists),
    needsFskit: isMac && !status.fskit_extension?.activated,
    hasUnsyncedBrowserServices: hasUnsyncedBrowserServices(browserProfiles),
  });
  const steps = mergeStepPlan(existing?.steps, recomputed, existing?.currentStep ?? 'welcome');
  return { steps, askConnect };
}
