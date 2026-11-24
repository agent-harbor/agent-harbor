/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The frame of the hosted auth pages' stories: the platform context of a
 * hosted deployment (so `PlatformOnly` renders the page) and the story
 * providers. The page itself is the production View over its ViewModel.
 */

import type { JSX } from 'solid-js';

import { FixedPlatformProvider, type PlatformCapabilities } from '../../contexts/PlatformContext';
import { HOSTED_CAPABILITIES } from '../../stand-ins/capabilities';
import { StorybookProviders } from '../MockProviders';

export function AuthPageFrame(props: {
  children: JSX.Element;
  /** The deployment's capabilities; default: hosted. */
  capabilities?: PlatformCapabilities;
}): JSX.Element {
  return (
    <StorybookProviders>
      <FixedPlatformProvider capabilities={props.capabilities ?? HOSTED_CAPABILITIES}>
        {props.children}
      </FixedPlatformProvider>
    </StorybookProviders>
  );
}
