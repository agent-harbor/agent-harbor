/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * PlatformOnly Guard Component
 *
 * Renders children when the specified platform capability is enabled.
 * Shows an UpgradeCTA when the capability is not available.
 */

import { Show, type JSX } from 'solid-js';
import type { PlatformCapabilities } from '~/contexts/PlatformContext';
import { usePlatform } from '~/contexts/PlatformContext';
import { UpgradeCTA } from './UpgradeCTA';

export interface PlatformOnlyProps {
  /** The platform capability required to show children. */
  feature: keyof PlatformCapabilities;
  /** Human-readable label for the feature (shown in the upgrade CTA). */
  featureLabel: string;
  children: JSX.Element;
}

export function PlatformOnly(props: PlatformOnlyProps) {
  const { capabilities } = usePlatform();

  return (
    <Show
      when={capabilities()[props.feature] === true}
      fallback={<UpgradeCTA featureLabel={props.featureLabel} />}
    >
      {props.children}
    </Show>
  );
}
