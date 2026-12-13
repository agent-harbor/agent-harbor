/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/welcome` page: the theme step of first-run onboarding on a page of its
 * own (Themes.md THM-9), a centred column on the page surface with the Agent
 * Harbor name above it and one "Continue". While the page asks the account
 * whether it already has a theme it shows only the page surface (a skip then
 * leaves without a flash of the step).
 */

import { Show } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { OnboardingThemeStep } from '../../components/onboarding/OnboardingThemeStep';
import type { WelcomePageVM } from './welcome-page-vm';

export function WelcomePageView(props: { vm: WelcomePageVM }) {
  return (
    <main
      class="min-h-screen bg-surface-page px-4 py-10 text-primary sm:py-16"
      data-testid="welcome-page"
    >
      <Show when={props.vm.phase() === 'asking'}>
        <div class="mx-auto flex w-full max-w-[640px] flex-col gap-6">
          <p class="m-0 text-sm font-medium text-secondary">{format(t`Welcome to Agent Harbor`)}</p>
          <OnboardingThemeStep
            headingLevel={1}
            accountLinked={props.vm.accountLinked()}
            actions={
              <button
                type="button"
                class="btn btn-primary"
                data-testid="welcome-continue"
                onClick={() => props.vm.continue()}
              >
                {format(t`Continue`)}
              </button>
            }
          />
        </div>
      </Show>
    </main>
  );
}
