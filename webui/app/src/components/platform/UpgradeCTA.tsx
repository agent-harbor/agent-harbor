/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Upgrade Call-to-Action Card
 *
 * Displayed when a platform feature is not available in the current deployment.
 * Shows the feature name and a link to learn more about Agent Harbor Platform.
 */

import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

export interface UpgradeCTAProps {
  featureLabel: string;
}

export function UpgradeCTA(props: UpgradeCTAProps) {
  return (
    <div
      class={`rounded-lg border ${SESSION_CARD_SURFACE} p-8`}
      data-testid="platform-feature-unavailable"
    >
      <div class="flex flex-col items-center justify-center py-12 text-center">
        <div class="flex h-16 w-16 items-center justify-center rounded-full bg-brand-light">
          <svg class="h-8 w-8 text-brand" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M13 10V3L4 14h7v7l9-11h-7z"
            />
          </svg>
        </div>

        <h2 class="mt-6 text-xl font-semibold text-heading">
          This feature requires Agent Harbor Platform
        </h2>

        <p class="mt-2 max-w-md text-secondary">
          <strong class="text-primary">{props.featureLabel}</strong> is available with Agent Harbor
          Platform. Upgrade to unlock this and other commercial features.
        </p>

        <a
          href="https://agent-harbor.com/platform"
          target="_blank"
          rel="noopener noreferrer"
          class="btn btn-primary mt-8 h-10 px-6 text-sm"
        >
          Learn More
          <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M10 6H6a2 2 0 00-2 2v10a2 2 0 002 2h10a2 2 0 002-2v-4M14 4h6m0 0v6m0-6L10 14"
            />
          </svg>
        </a>
      </div>
    </div>
  );
}
