/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ApiKeyOnboardingForm (specs/Account-Onboarding.md OB6): the key form
 * renders the descriptor's fields, submits them once, shows the server's
 * verdict, and never renders the key back.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';
import type { CreateAccountRequest, CreateAccountResponse } from '@agent-harbor/rest-client';

import { ApiKeyOnboardingForm } from '../ApiKeyOnboardingForm';
import { onboardingForm } from '../../../viewmodel/onboarding-vm';

const SECRET = 'OB6MARKER-secret-key';

function keyForm() {
  const form = onboardingForm({
    provider: 'minimax',
    displayName: 'MiniMax',
    keepSignedIn: { available: false },
    issuedToken: { available: false },
    defaultAutonomy: 'human_always',
    onboardingMethods: [
      {
        kind: 'api_key',
        credentialKind: 'static-key',
        custody: 'shared',
        preferred: true,
        label: 'API key',
        helpUrl: 'https://platform.minimax.io',
        fields: [
          { name: 'api_key', label: 'API key', required: true, secret: true },
          { name: 'group_id', label: 'Group ID', required: true, secret: false },
        ],
      },
    ],
  });
  if (form.kind !== 'api_key') throw new Error('key form');
  return form;
}

function renderForm(onSubmit: (request: CreateAccountRequest) => Promise<CreateAccountResponse>) {
  render(() => (
    <ApiKeyOnboardingForm
      provider="minimax"
      displayName="MiniMax"
      form={keyForm()}
      onSubmit={onSubmit}
      onCancel={() => {}}
    />
  ));
}

function type(testId: string, value: string) {
  fireEvent.input(screen.getByTestId(testId), { target: { value } });
}

afterEach(() => cleanup());

describe('ApiKeyOnboardingForm', () => {
  it('submits the declared fields once, shows the verdict and forgets the key', async () => {
    const sent: CreateAccountRequest[] = [];
    renderForm(async request => {
      sent.push(request);
      return {
        label: 'minimax',
        provider: 'minimax',
        accountId: 'opencode:minimax',
        method: 'api_key',
        credentialKind: 'static-key',
        probe: { status: 'verified', windows: 2, limitsKnown: false },
        changed: true,
      };
    });
    const secret = screen.getByTestId('add-account-field-api_key') as HTMLInputElement;
    expect(secret.type).toBe('password');
    expect(screen.getByTestId('add-account-key-help').getAttribute('href')).toBe(
      'https://platform.minimax.io',
    );

    type('add-account-field-api_key', SECRET);
    type('add-account-field-group_id', 'g-1');
    fireEvent.submit(screen.getByTestId('add-account-key-form'));

    await waitFor(() => expect(screen.getByTestId('add-account-key-done')).toBeTruthy());
    expect(sent).toEqual([
      { provider: 'minimax', method: 'api_key', fields: { api_key: SECRET, group_id: 'g-1' } },
    ]);
    // The key is cleared after the submit.
    expect(secret.value).toBe('');
    expect(document.body.innerHTML).not.toContain(SECRET);
  });

  it('refuses a missing field before sending, and shows a refusal without the key', async () => {
    const sent: CreateAccountRequest[] = [];
    renderForm(async request => {
      sent.push(request);
      throw new Error('minimax refused this key; nothing was stored.');
    });
    type('add-account-field-api_key', SECRET);
    fireEvent.submit(screen.getByTestId('add-account-key-form'));
    await waitFor(() =>
      expect(screen.getByTestId('add-account-key-error').textContent).toContain('Group ID'),
    );
    expect(sent).toEqual([]);

    type('add-account-field-api_key', SECRET);
    type('add-account-field-group_id', 'g-1');
    fireEvent.submit(screen.getByTestId('add-account-key-form'));
    await waitFor(() =>
      expect(screen.getByTestId('add-account-key-error').textContent).toContain('refused'),
    );
    expect(sent.length).toBe(1);
    expect(document.body.innerHTML).not.toContain(SECRET);
  });
});
