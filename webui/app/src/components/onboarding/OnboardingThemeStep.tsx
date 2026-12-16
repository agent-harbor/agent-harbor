/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * OnboardingThemeStep: the theme step of first-run onboarding
 * (specs/Design-System/Themes.md THM-9), shown by the WebUI's `/welcome` page
 * (the hosted app's onboarding subset) and by the Desktop App's wizard (its
 * Theme step, electron-app/src/renderer/onboarding/theme-screen.tsx).
 *
 * It is the one theme list, `ThemeList` in its `page` layout (the grid of
 * live preview cards Settings shows), under a heading and a line that says
 * where the choice goes; there is no chooser of its own. A choice applies at
 * once to the whole page, so the page is the preview, and is saved as
 * Settings saves it (the device's copy and the account, THM-8). The host draws
 * the actions in `actions` ("Continue", and the wizard's "Back").
 */

import { Show, type JSX } from 'solid-js';

import { format, type Msg, t } from '@agent-harbor/webui-shared/l10n';

import { ThemeList } from '../common/ThemeList';

export interface OnboardingThemeStepProps {
  /**
   * Whether the account keeps the choice (THM-9a): "We'll use it everywhere
   * you sign in", else "Saved on this computer".
   */
  accountLinked: boolean;
  /** The host's buttons, after the list. */
  actions?: JSX.Element;
  /** The heading's level: a page's `h1`, a wizard step's `h2`. */
  headingLevel?: 1 | 2;
}

export const ONBOARDING_THEME_HEADING: Msg = t`Choose a theme`;

export function OnboardingThemeStep(props: OnboardingThemeStepProps) {
  const heading = (
    <span id="onboarding-theme-heading" class="text-xl font-semibold text-heading">
      {format(ONBOARDING_THEME_HEADING)}
    </span>
  );
  return (
    <section
      class="flex flex-col gap-4"
      aria-labelledby="onboarding-theme-heading"
      data-testid="onboarding-theme-step"
    >
      <div class="flex flex-col gap-1">
        {props.headingLevel === 1 ? <h1 class="m-0">{heading}</h1> : <h2 class="m-0">{heading}</h2>}
        <p class="m-0 text-sm text-secondary" data-testid="onboarding-theme-description">
          {format(t`Pick how Agent Harbor looks.`)}{' '}
          {props.accountLinked
            ? format(t`We'll use it everywhere you sign in to Agent Harbor.`)
            : format(t`Saved on this computer.`)}
        </p>
      </div>
      <ThemeList
        layout="page"
        itemTestIdPrefix="onboarding-theme"
        aria-labelledby="onboarding-theme-heading"
        data-testid="onboarding-theme-list"
      />
      <p class="m-0 text-xs text-muted">
        {format(t`You can change it any time from the menu or in Settings.`)}
      </p>
      <Show when={props.actions}>
        <div class="onboarding-theme-actions flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          {props.actions}
        </div>
      </Show>
    </section>
  );
}
