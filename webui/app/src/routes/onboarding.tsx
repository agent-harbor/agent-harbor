/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Onboarding Page
 *
 * Multi-step wizard shown after first sign-up when the user has no organization.
 * Steps: Create Organization -> Choose Plan -> Invite Team (optional).
 */

import { createSignal, For, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { useNavigate } from '@solidjs/router';
import { apiClient } from '~/lib/api';
import {
  generateSlug,
  validateOrgForm,
  validateInviteEntry,
  PLAN_FEATURES,
  type OnboardingStep,
  type PlanChoice,
  type InviteEntry,
} from '@agent-harbor/platform/src/viewmodel/onboarding-vm';

const STEPS: OnboardingStep[] = ['create-org', 'choose-plan', 'invite-team'];
const STEP_LABELS: Record<OnboardingStep, string> = {
  'create-org': 'Create Organization',
  'choose-plan': 'Choose Plan',
  'invite-team': 'Invite Team',
};

export default function OnboardingRoute() {
  const navigate = useNavigate();

  const [currentStep, setCurrentStep] = createSignal<OnboardingStep>('create-org');
  const [orgName, setOrgName] = createSignal('');
  const [orgSlug, setOrgSlug] = createSignal('');
  const [slugManuallyEdited, setSlugManuallyEdited] = createSignal(false);
  const [selectedPlan, setSelectedPlan] = createSignal<PlanChoice>('free');
  const [invites, setInvites] = createSignal<InviteEntry[]>([{ email: '', role: 'operator' }]);
  const [errors, setErrors] = createSignal<Record<string, string>>({});
  const [serverError, setServerError] = createSignal('');
  const [submitting, setSubmitting] = createSignal(false);

  const stepIndex = () => STEPS.indexOf(currentStep());

  function handleOrgNameInput(value: string) {
    setOrgName(value);
    if (!slugManuallyEdited()) {
      setOrgSlug(generateSlug(value));
    }
  }

  function handleSlugInput(value: string) {
    setSlugManuallyEdited(true);
    setOrgSlug(value);
  }

  function goNext() {
    setServerError('');

    if (currentStep() === 'create-org') {
      const validationErrors = validateOrgForm({ name: orgName(), slug: orgSlug() });
      setErrors(validationErrors);
      if (Object.keys(validationErrors).length > 0) return;
      setCurrentStep('choose-plan');
    } else if (currentStep() === 'choose-plan') {
      setCurrentStep('invite-team');
    }
  }

  function goBack() {
    setServerError('');
    setErrors({});
    if (currentStep() === 'choose-plan') {
      setCurrentStep('create-org');
    } else if (currentStep() === 'invite-team') {
      setCurrentStep('choose-plan');
    }
  }

  function addInviteRow() {
    setInvites(prev => [...prev, { email: '', role: 'operator' }]);
  }

  function updateInvite(index: number, field: 'email' | 'role', value: string) {
    setInvites(prev =>
      prev.map((entry, i) => (i === index ? { ...entry, [field]: value } : entry)),
    );
  }

  function removeInvite(index: number) {
    setInvites(prev => prev.filter((_, i) => i !== index));
  }

  async function handleFinish() {
    setServerError('');
    setSubmitting(true);

    try {
      const org = await apiClient.createOrg({
        name: orgName(),
        slug: orgSlug(),
        plan: selectedPlan(),
      });

      const validInvites = invites().filter(inv => inv.email.trim());
      if (validInvites.length > 0) {
        for (const inv of validInvites) {
          const invErrors = validateInviteEntry(inv);
          if (Object.keys(invErrors).length > 0) {
            setErrors(invErrors);
            setSubmitting(false);
            return;
          }
        }

        await apiClient.inviteMembers(org.id, {
          invitations: validInvites.map(inv => ({
            email: inv.email,
            role: inv.role,
          })),
        });
      }

      navigate('/portal');
    } catch (err: unknown) {
      setServerError(
        err instanceof Error ? err.message : 'Something went wrong. Please try again.',
      );
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <>
      <Title>Get Started - Agent Harbor</Title>
      <div class="flex min-h-screen items-center justify-center bg-surface-page px-4">
        <div class="w-full max-w-lg">
          {/* Logo */}
          <div class="mb-8 text-center">
            <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
            <p class="mt-2 text-sm text-secondary">Set up your workspace</p>
          </div>

          {/* Progress indicator */}
          <div class="mb-8 flex items-center justify-center gap-2">
            <For each={STEPS}>
              {(step, i) => (
                <div class="flex items-center gap-2">
                  <div
                    class={`flex h-8 w-8 items-center justify-center rounded-full font-mono text-sm font-semibold ${
                      i() <= stepIndex()
                        ? 'bg-brand-primary text-inverse'
                        : 'border border-default text-muted'
                    }`}
                  >
                    {i() + 1}
                  </div>
                  <span
                    class={`hidden font-mono text-xs sm:inline ${
                      i() <= stepIndex() ? 'text-primary' : 'text-muted'
                    }`}
                  >
                    {STEP_LABELS[step]}
                  </span>
                  <Show when={i() < STEPS.length - 1}>
                    <div class="mx-1 h-px w-6 bg-border-default" />
                  </Show>
                </div>
              )}
            </For>
          </div>

          {/* Card */}
          <div class="rounded-lg border border-default bg-surface-card p-8">
            <Show when={serverError()}>
              <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-status-error">
                {serverError()}
              </div>
            </Show>

            {/* Step 1: Create Organization */}
            <Show when={currentStep() === 'create-org'}>
              <h2 class="mb-6 font-mono text-lg font-semibold text-primary">
                Create your organization
              </h2>
              <div class="space-y-4">
                <div>
                  <label for="orgName" class="mb-1.5 block font-mono text-sm text-primary">
                    Organization Name
                  </label>
                  <input
                    id="orgName"
                    type="text"
                    value={orgName()}
                    onInput={e => handleOrgNameInput(e.currentTarget.value)}
                    placeholder="Acme Corp"
                    class="w-full rounded-md border border-default bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                  />
                  <Show when={errors()['name']}>
                    <p class="mt-1 text-xs text-status-error">{errors()['name']}</p>
                  </Show>
                </div>

                <div>
                  <label for="orgSlug" class="mb-1.5 block font-mono text-sm text-primary">
                    URL Slug
                  </label>
                  <div class="flex items-center">
                    <span class="mr-2 font-mono text-sm text-muted">harbor.dev/</span>
                    <input
                      id="orgSlug"
                      type="text"
                      value={orgSlug()}
                      onInput={e => handleSlugInput(e.currentTarget.value)}
                      placeholder="acme-corp"
                      class="w-full rounded-md border border-default bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                    />
                  </div>
                  <Show when={errors()['slug']}>
                    <p class="mt-1 text-xs text-status-error">{errors()['slug']}</p>
                  </Show>
                </div>
              </div>
            </Show>

            {/* Step 2: Choose Plan */}
            <Show when={currentStep() === 'choose-plan'}>
              <h2 class="mb-6 font-mono text-lg font-semibold text-primary">Choose your plan</h2>
              <div class="space-y-3">
                <For each={['free', 'team', 'enterprise'] as PlanChoice[]}>
                  {plan => {
                    const info = PLAN_FEATURES[plan];
                    return (
                      <button
                        type="button"
                        onClick={() => setSelectedPlan(plan)}
                        class={`w-full rounded-md border p-4 text-left transition-colors ${
                          selectedPlan() === plan
                            ? 'border-brand-primary bg-brand-light'
                            : 'border-default bg-surface-overlay hover:border-subtle'
                        }`}
                      >
                        <div class="flex items-center justify-between">
                          <span class="font-mono text-sm font-semibold text-primary">
                            {info.name}
                          </span>
                          <span class="font-mono text-sm text-brand-primary">{info.price}</span>
                        </div>
                        <ul class="mt-2 space-y-1">
                          <For each={info.features}>
                            {feature => (
                              <li class="font-mono text-xs text-secondary">- {feature}</li>
                            )}
                          </For>
                        </ul>
                      </button>
                    );
                  }}
                </For>
              </div>
            </Show>

            {/* Step 3: Invite Team */}
            <Show when={currentStep() === 'invite-team'}>
              <h2 class="mb-6 font-mono text-lg font-semibold text-primary">Invite your team</h2>
              <p class="mb-4 font-mono text-xs text-secondary">
                Optional. You can always invite team members later.
              </p>
              <div class="space-y-3">
                <For each={invites()}>
                  {(invite, i) => (
                    <div class="flex items-start gap-2">
                      <div class="flex-1">
                        <input
                          type="email"
                          value={invite.email}
                          onInput={e => updateInvite(i(), 'email', e.currentTarget.value)}
                          placeholder="colleague@example.com"
                          class="w-full rounded-md border border-default bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                        />
                      </div>
                      <div class="relative">
                        <select
                          value={invite.role}
                          onChange={e => updateInvite(i(), 'role', e.currentTarget.value)}
                          class="appearance-none cursor-pointer rounded-md border border-default bg-surface-overlay px-2 py-2 pr-7 font-mono text-sm text-primary focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                        >
                          <option value="admin">Admin</option>
                          <option value="operator">Operator</option>
                          <option value="viewer">Viewer</option>
                        </select>
                        <svg
                          class="pointer-events-none absolute right-1.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                          fill="none"
                          stroke="currentColor"
                          viewBox="0 0 24 24"
                          aria-hidden="true"
                        >
                          <path
                            stroke-linecap="round"
                            stroke-linejoin="round"
                            stroke-width="2"
                            d="M19 9l-7 7-7-7"
                          />
                        </svg>
                      </div>
                      <Show when={invites().length > 1}>
                        <button
                          type="button"
                          onClick={() => removeInvite(i())}
                          class="rounded-md px-2 py-2 text-muted hover:text-status-error"
                        >
                          X
                        </button>
                      </Show>
                    </div>
                  )}
                </For>
                <Show when={errors()['email']}>
                  <p class="text-xs text-status-error">{errors()['email']}</p>
                </Show>
                <button
                  type="button"
                  onClick={addInviteRow}
                  class="font-mono text-sm text-brand-primary hover:text-brand-hover"
                >
                  + Add another
                </button>
              </div>
            </Show>

            {/* Navigation buttons */}
            <div class="mt-8 flex items-center justify-between">
              <Show when={stepIndex() > 0} fallback={<div />}>
                <button
                  type="button"
                  onClick={goBack}
                  class="rounded-md border border-default px-4 py-2 font-mono text-sm text-primary hover:text-heading"
                >
                  Back
                </button>
              </Show>

              <div class="flex gap-3">
                <Show when={currentStep() === 'invite-team'}>
                  <button
                    type="button"
                    onClick={handleFinish}
                    disabled={submitting()}
                    class="rounded-md border border-default px-4 py-2 font-mono text-sm text-primary hover:text-heading disabled:opacity-50"
                  >
                    Skip
                  </button>
                </Show>

                <Show when={currentStep() !== 'invite-team'}>
                  <button
                    type="button"
                    onClick={goNext}
                    class="rounded-md bg-brand-primary px-6 py-2 font-mono text-sm font-semibold text-inverse transition-colors hover:bg-brand-hover"
                  >
                    Next
                  </button>
                </Show>

                <Show when={currentStep() === 'invite-team'}>
                  <button
                    type="button"
                    onClick={handleFinish}
                    disabled={submitting()}
                    class="rounded-md bg-brand-primary px-6 py-2 font-mono text-sm font-semibold text-inverse transition-colors hover:bg-brand-hover disabled:opacity-50"
                  >
                    {submitting() ? 'Creating...' : 'Finish'}
                  </button>
                </Show>
              </div>
            </div>
          </div>
        </div>
      </div>
    </>
  );
}
