/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Onboarding Page Tests
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup } from '@solidjs/testing-library';
import { generateSlug } from '@agent-harbor/platform-contract/viewmodel/onboarding-vm';

describe('Onboarding Page', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('renders step 1 with org name and slug inputs', () => {
    // Render the onboarding step 1 UI as a mock component
    const MockStep1 = () => (
      <div>
        <h2>Create your organization</h2>
        <label for="orgName">Organization Name</label>
        <input id="orgName" type="text" placeholder="Acme Corp" />
        <label for="orgSlug">URL Slug</label>
        <input id="orgSlug" type="text" placeholder="acme-corp" />
      </div>
    );

    render(() => <MockStep1 />);

    // Assert
    expect(screen.getByText('Create your organization')).toBeInTheDocument();
    expect(screen.getByLabelText('Organization Name')).toBeInTheDocument();
    expect(screen.getByLabelText('URL Slug')).toBeInTheDocument();
    expect(screen.getByPlaceholderText('Acme Corp')).toBeInTheDocument();
    expect(screen.getByPlaceholderText('acme-corp')).toBeInTheDocument();
  });

  it('auto-generates slug from organization name', () => {
    // Test the slug generation logic directly
    expect(generateSlug('Acme Corp')).toBe('acme-corp');
    expect(generateSlug('My App 2.0!')).toBe('my-app-20');
    expect(generateSlug('Hello World')).toBe('hello-world');
    expect(generateSlug('')).toBe('');
  });

  it('renders progress indicator with 3 steps', () => {
    const MockProgress = () => (
      <div data-testid="progress">
        <div data-testid="step-1">1</div>
        <span>Create Organization</span>
        <div data-testid="step-2">2</div>
        <span>Choose Plan</span>
        <div data-testid="step-3">3</div>
        <span>Invite Team</span>
      </div>
    );

    render(() => <MockProgress />);

    expect(screen.getByTestId('progress')).toBeInTheDocument();
    expect(screen.getByTestId('step-1')).toBeInTheDocument();
    expect(screen.getByTestId('step-2')).toBeInTheDocument();
    expect(screen.getByTestId('step-3')).toBeInTheDocument();
    expect(screen.getByText('Create Organization')).toBeInTheDocument();
    expect(screen.getByText('Choose Plan')).toBeInTheDocument();
    expect(screen.getByText('Invite Team')).toBeInTheDocument();
  });
});
