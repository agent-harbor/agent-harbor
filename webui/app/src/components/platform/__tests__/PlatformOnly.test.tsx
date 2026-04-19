/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect } from 'vitest';
import { render } from '@solidjs/testing-library';
import { UpgradeCTA } from '../UpgradeCTA';

describe('UpgradeCTA', () => {
  it('renders the feature label', () => {
    const { getByText } = render(() => <UpgradeCTA featureLabel="Team Management" />);

    expect(getByText('Team Management')).toBeTruthy();
    expect(getByText('This feature requires Agent Harbor Platform')).toBeTruthy();
  });

  it('renders the learn more link', () => {
    const { getByText } = render(() => <UpgradeCTA featureLabel="Billing" />);

    const link = getByText('Learn More');
    expect(link).toBeTruthy();
    expect(link.closest('a')?.getAttribute('href')).toBe('https://agent-harbor.com/platform');
  });
});
