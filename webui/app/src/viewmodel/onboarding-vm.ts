/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account onboarding view model (specs/Account-Onboarding.md OB6).
 *
 * Pure functions over the capability descriptor, so the Add-account flow
 * renders whatever the server's catalog declares and hard-codes no provider's
 * auth: the picker comes from `GET /api/v1/login-capabilities`, and a
 * provider whose preferred method is `api_key` gets a key form built from the
 * method's declared fields. A method kind this version does not know renders
 * as "not supported here" rather than a blank screen (§"Resilience").
 *
 * The never-render-secret invariant: a secret field is a password input, its
 * value is only ever sent in the request this module builds, and nothing
 * here returns a field value for display.
 */

import type {
  CreateAccountRequest,
  CreateAccountResponse,
  LoginCapabilitiesResponse,
  LoginProvidersResponse,
  OnboardingField,
  OnboardingMethod,
} from '@agent-harbor/rest-client';

/** A provider button of the picker. */
export interface PickerProvider {
  id: string;
  label: string;
  /** `Paste an API key` for a key provider, `Sign in` otherwise. */
  hint: string;
}

/**
 * The picker's providers when the listing cannot be fetched (an older server
 * without `GET /login-capabilities`): the providers every server serves, so
 * the flow still works rather than showing nothing.
 */
export const FALLBACK_PROVIDERS: PickerProvider[] = [
  { id: 'chatgpt', label: 'ChatGPT', hint: 'Sign in' },
  { id: 'claude', label: 'Claude', hint: 'Sign in' },
  { id: 'gemini', label: 'Gemini', hint: 'Sign in' },
  { id: 'cursor', label: 'Cursor', hint: 'Sign in' },
  { id: 'grok', label: 'Grok', hint: 'Sign in' },
];

/** The picker's providers: the server's listing, else {@link FALLBACK_PROVIDERS}. */
export function pickerProviders(listing: LoginProvidersResponse | null): PickerProvider[] {
  if (!listing || listing.providers.length === 0) return FALLBACK_PROVIDERS;
  return listing.providers.map(provider => ({
    id: provider.provider,
    label: provider.displayName,
    hint: provider.preferredMethod === 'api_key' ? 'Paste an API key' : 'Sign in',
  }));
}

/** One input of the key form. */
export interface FormFieldModel {
  name: string;
  label: string;
  required: boolean;
  /** `password` for a secret (never echoed), `text` otherwise. */
  inputType: 'password' | 'text';
  helpUrl: string | null;
}

/** What the consent step renders for a provider. */
export type OnboardingFormModel =
  | {
      kind: 'api_key';
      method: OnboardingMethod;
      /** What the dashboard calls the credential (`API key`). */
      title: string;
      helpUrl: string | null;
      fields: FormFieldModel[];
    }
  /** The existing browser sign-in and enroll flow. */
  | { kind: 'login' }
  /** A method this version cannot drive: point to the CLI instead. */
  | { kind: 'unsupported'; label: string };

const LOGIN_KINDS = new Set(['browser_session', 'setup_token', 'cli_login', 'oauth_device']);

function fieldModel(field: OnboardingField): FormFieldModel {
  return {
    name: field.name,
    label: field.label,
    required: field.required,
    inputType: field.secret ? 'password' : 'text',
    helpUrl: field.helpUrl ?? null,
  };
}

/**
 * The form the consent step renders: the preferred method (else the first),
 * read defensively. A descriptor without `onboardingMethods` (an older
 * server) keeps the existing sign-in flow.
 */
export function onboardingForm(caps: LoginCapabilitiesResponse): OnboardingFormModel {
  const methods = caps.onboardingMethods ?? [];
  const method = methods.find(candidate => candidate.preferred) ?? methods[0];
  if (!method) return { kind: 'login' };
  if (method.kind === 'api_key') {
    return {
      kind: 'api_key',
      method,
      title: method.label,
      helpUrl: method.helpUrl ?? null,
      fields: (method.fields ?? []).map(fieldModel),
    };
  }
  if (LOGIN_KINDS.has(method.kind)) return { kind: 'login' };
  return { kind: 'unsupported', label: method.label };
}

/** The names of the required fields that are blank, for the inline check. */
export function missingFields(
  form: Extract<OnboardingFormModel, { kind: 'api_key' }>,
  values: Record<string, string>,
): string[] {
  return form.fields
    .filter(field => field.required && !(values[field.name] ?? '').trim())
    .map(field => field.label);
}

/** The `POST /api/v1/accounts` body for the form's values. */
export function createAccountRequest(
  provider: string,
  form: Extract<OnboardingFormModel, { kind: 'api_key' }>,
  values: Record<string, string>,
  label: string,
): CreateAccountRequest {
  const fields: Record<string, string> = {};
  for (const field of form.fields) {
    const value = (values[field.name] ?? '').trim();
    if (value) fields[field.name] = value;
  }
  const trimmedLabel = label.trim();
  return {
    provider,
    method: 'api_key',
    ...(trimmedLabel ? { label: trimmedLabel } : {}),
    fields,
  };
}

/** The sentence shown after a key was stored; it names no field value. */
export function describeCreated(response: CreateAccountResponse): string {
  const where = `${response.label} (${response.accountId})`;
  switch (response.probe.status) {
    case 'verified':
      return response.probe.limitsKnown
        ? `Added ${where}; the provider accepted the key.`
        : `Added ${where}; the provider accepted the key. Its limits are not readable yet.`;
    case 'unverified':
      return `Added ${where} without checking it; it is verified on first use.`;
    case 'unchanged':
      return `${where} already holds this key; nothing changed.`;
  }
}
