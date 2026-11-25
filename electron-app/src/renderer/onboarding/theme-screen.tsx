/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Step 3: Theme (specs/User-Onboarding.md § Step 3: Theme;
 * specs/Design-System/Themes.md THM-9).
 *
 * The step is the WebUI's own `OnboardingThemeStep` (the one `ThemeList` in
 * its page layout, the grid of live preview cards Settings shows), not a
 * chooser of the wizard's. A card applies its theme to the whole wizard at
 * once (the wizard is drawn on the WebUI's tokens, `wizard.css`); "Continue"
 * hands the choice to the main process, which keeps it for the run and writes
 * it to the account best-effort.
 */

import { createSignal, Show } from 'solid-js';

import { OnboardingThemeStep } from '../../../../webui/app/src/components/onboarding/OnboardingThemeStep';
import { useTheme } from '../../../../webui/app/src/contexts/ThemeContext';
import type { OnboardingStatus, WizardState } from '../../main/onboarding-wizard/wizard-state';

interface ThemeScreenProps {
  state: WizardState;
  status: OnboardingStatus;
  onNext: () => Promise<void> | void;
  onBack: () => Promise<void> | void;
}

export const ThemeScreen = (props: ThemeScreenProps) => {
  const theme = useTheme();
  const [saving, setSaving] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);

  // The account keeps the choice once this machine is signed in to a hub that
  // keeps preferences; otherwise it stays on this computer (THM-9a).
  const accountLinked = () =>
    props.state.signedIn || props.status.platformConnection?.signedIn === true;

  const confirm = async () => {
    setSaving(true);
    setError(null);
    try {
      const result = await (window as any).electron.wizardSetTheme(theme.setting());
      if (!result?.success) {
        setError(result?.error || 'Could not save the theme');
        return;
      }
      await props.onNext();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not save the theme');
    } finally {
      setSaving(false);
    }
  };

  return (
    <div class="screen theme-screen" data-testid="theme-screen">
      <OnboardingThemeStep accountLinked={accountLinked()} />
      <Show when={error()}>
        <p class="screen-error" data-testid="theme-error">
          {error()}
        </p>
      </Show>
      <div class="screen-actions">
        <button
          type="button"
          class="btn-secondary"
          onClick={() => void props.onBack()}
          data-testid="theme-back"
        >
          Back
        </button>
        <button
          type="button"
          class="btn-primary"
          onClick={() => void confirm()}
          disabled={saving()}
          data-testid="theme-continue"
        >
          Continue
        </button>
      </div>
    </div>
  );
};
