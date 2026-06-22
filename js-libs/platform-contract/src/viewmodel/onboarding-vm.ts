/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Onboarding ViewModel
 *
 * Pure validation and data logic for the onboarding wizard.
 * No framework dependencies -- consumed by SolidJS route components
 * via simple function calls.
 */

// =============================================================================
// Types
// =============================================================================

/** Steps in the onboarding wizard. */
export type OnboardingStep = 'create-org' | 'choose-plan' | 'invite-team';

/** Shape of the organization creation form data. */
export interface OrgFormData {
  name: string;
  slug: string;
}

/** Available plan choices. */
export type PlanChoice = 'free' | 'team' | 'enterprise';

/** A single invitation entry. */
export interface InviteEntry {
  email: string;
  role: 'admin' | 'operator' | 'viewer';
}

// =============================================================================
// Plan features
// =============================================================================

/** Plan feature metadata for display in the plan selection step. */
export const PLAN_FEATURES: Record<
  PlanChoice,
  { name: string; price: string; features: string[]; cta: string }
> = {
  free: {
    name: 'Free',
    price: '$0',
    features: ['Up to 2 team members', 'BYO executors', '100 tasks/month'],
    cta: 'Get Started',
  },
  team: {
    name: 'Team',
    price: '$15/seat/mo',
    features: ['Unlimited members', 'Managed executors', 'Unlimited tasks', 'RBAC', 'Audit logs'],
    cta: 'Start Free Trial',
  },
  enterprise: {
    name: 'Enterprise',
    price: 'Custom',
    features: ['Everything in Team', 'Dedicated executors', 'SSO', 'SLA'],
    cta: 'Contact Sales',
  },
};

// =============================================================================
// Slug generation
// =============================================================================

/**
 * Generates a URL-safe slug from an organization name.
 *
 * Converts to lowercase, replaces spaces and special characters with hyphens,
 * collapses consecutive hyphens, and trims leading/trailing hyphens.
 */
export function generateSlug(name: string): string {
  return name
    .toLowerCase()
    .replace(/[^a-z0-9\s-]/g, '')
    .replace(/[\s]+/g, '-')
    .replace(/-+/g, '-')
    .replace(/^-|-$/g, '');
}

// =============================================================================
// Validation helpers
// =============================================================================

/**
 * Validates the organization creation form.
 * @returns A record of field name to error message. Empty record means valid.
 */
export function validateOrgForm(data: OrgFormData): Record<string, string> {
  const errors: Record<string, string> = {};

  if (!data.name.trim()) {
    errors['name'] = 'Organization name is required';
  }

  if (!data.slug.trim()) {
    errors['slug'] = 'Slug is required';
  } else if (!/^[a-z0-9][a-z0-9-]*[a-z0-9]$/.test(data.slug) && data.slug.length > 1) {
    errors['slug'] = 'Slug must contain only lowercase letters, numbers, and hyphens';
  } else if (data.slug.length === 1 && !/^[a-z0-9]$/.test(data.slug)) {
    errors['slug'] = 'Slug must contain only lowercase letters, numbers, and hyphens';
  } else if (data.slug.length < 2) {
    errors['slug'] = 'Slug must be at least 2 characters';
  }

  return errors;
}

/**
 * Validates a single invite entry.
 * @returns A record of field name to error message. Empty record means valid.
 */
export function validateInviteEntry(entry: InviteEntry): Record<string, string> {
  const errors: Record<string, string> = {};

  if (!entry.email.trim()) {
    errors['email'] = 'Email is required';
  } else {
    const emailRegex = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
    if (!emailRegex.test(entry.email)) {
      errors['email'] = 'Please enter a valid email address';
    }
  }

  const validRoles = ['admin', 'operator', 'viewer'];
  if (!validRoles.includes(entry.role)) {
    errors['role'] = 'Invalid role';
  }

  return errors;
}

// =============================================================================
// Wizard step state machine
// =============================================================================
//
// The wizard is a strict linear flow Create Org → Choose Plan → Invite Team.
// The transitions are pure functions over a `WizardState` so the view layer only
// threads the result through a Solid signal, and the VM tests
// (`test_wizard_step_transitions` / `test_wizard_step_validation`) can drive the
// whole flow without a DOM.

/** The ordered list of wizard steps. The order IS the navigation order. */
export const ONBOARDING_STEPS: readonly OnboardingStep[] = [
  'create-org',
  'choose-plan',
  'invite-team',
] as const;

/** Human labels for each step (shown in the progress indicator). */
export const STEP_LABELS: Record<OnboardingStep, string> = {
  'create-org': 'Create Organization',
  'choose-plan': 'Choose Plan',
  'invite-team': 'Invite Team',
};

/** All wizard data, accumulated across steps. */
export interface WizardData {
  org: OrgFormData;
  plan: PlanChoice;
  invites: InviteEntry[];
}

/** Immutable snapshot of the wizard's position + collected data + errors. */
export interface WizardState {
  step: OnboardingStep;
  data: WizardData;
  /** Per-field validation errors for the CURRENT step (empty when valid). */
  errors: Record<string, string>;
}

/** The zero-index of a step in the linear flow (`-1` if unknown). */
export function stepIndex(step: OnboardingStep): number {
  return ONBOARDING_STEPS.indexOf(step);
}

/** The first/initial wizard state (Create Org, empty data, free plan default). */
export function initialWizardState(): WizardState {
  return {
    step: 'create-org',
    data: {
      org: { name: '', slug: '' },
      // The free plan is always offered so onboarding can complete with no
      // payment — see `PLAN_FEATURES.free`.
      plan: 'free',
      invites: [{ email: '', role: 'operator' }],
    },
    errors: {},
  };
}

/** Whether the wizard is on its last step (Invite Team). */
export function isLastStep(step: OnboardingStep): boolean {
  return stepIndex(step) === ONBOARDING_STEPS.length - 1;
}

/** Whether the wizard is on its first step (Create Org). */
export function isFirstStep(step: OnboardingStep): boolean {
  return stepIndex(step) === 0;
}

/**
 * Validate ONLY the data the given step owns.
 *   * create-org → the org name/slug form
 *   * choose-plan → the plan choice (always valid; a plan is always selected)
 *   * invite-team → every NON-EMPTY invite row (empty rows are dropped on
 *     finish, so they are not errors here)
 * @returns field→message errors for the step (empty record means valid).
 */
export function validateStep(step: OnboardingStep, data: WizardData): Record<string, string> {
  switch (step) {
    case 'create-org':
      return validateOrgForm(data.org);
    case 'choose-plan':
      // A plan is always selected (defaults to free); guard against a tampered
      // value defensively.
      return data.plan in PLAN_FEATURES ? {} : { plan: 'Please choose a plan' };
    case 'invite-team': {
      // Validate only the rows the user actually filled in. The first invalid
      // row's errors are surfaced (keyed by field) so the view can highlight it.
      for (const entry of data.invites) {
        if (!entry.email.trim()) continue;
        const errs = validateInviteEntry(entry);
        if (Object.keys(errs).length > 0) return errs;
      }
      return {};
    }
  }
}

/**
 * Attempt to advance to the next step. If the current step fails validation, the
 * returned state stays on the same step and carries the validation errors. On
 * the last step this is a no-op (use the finish submission instead).
 */
export function goToNextStep(state: WizardState): WizardState {
  const errors = validateStep(state.step, state.data);
  if (Object.keys(errors).length > 0) {
    return { ...state, errors };
  }
  if (isLastStep(state.step)) {
    return { ...state, errors: {} };
  }
  const next = ONBOARDING_STEPS[stepIndex(state.step) + 1]!;
  return { ...state, step: next, errors: {} };
}

/**
 * Move back to the previous step (clears any errors). No-op on the first step.
 * Going back never validates — the user is editing, not committing.
 */
export function goToPreviousStep(state: WizardState): WizardState {
  if (isFirstStep(state.step)) {
    return { ...state, errors: {} };
  }
  const prev = ONBOARDING_STEPS[stepIndex(state.step) - 1]!;
  return { ...state, step: prev, errors: {} };
}

/** Set the org form fields (replaces the org slice; clears errors). */
export function setOrgData(state: WizardState, org: OrgFormData): WizardState {
  return { ...state, data: { ...state.data, org }, errors: {} };
}

/** Select a plan (clears errors). */
export function setPlan(state: WizardState, plan: PlanChoice): WizardState {
  return { ...state, data: { ...state.data, plan }, errors: {} };
}

/** Replace the invite rows (clears errors). */
export function setInvites(state: WizardState, invites: InviteEntry[]): WizardState {
  return { ...state, data: { ...state.data, invites }, errors: {} };
}

/** Drop empty invite rows — what actually gets sent to the backend on finish. */
export function nonEmptyInvites(invites: InviteEntry[]): InviteEntry[] {
  return invites.filter(inv => inv.email.trim().length > 0);
}

// =============================================================================
// Finish submission (create org → optionally invite team)
// =============================================================================

/** Lifecycle state of the final create-org submission. */
export type OnboardingSubmitStatus = 'idle' | 'submitting' | 'success' | 'error';

/** Immutable snapshot of the finish submission. */
export interface OnboardingSubmitState {
  status: OnboardingSubmitStatus;
  /** Per-field validation errors (empty when none). */
  fieldErrors: Record<string, string>;
  /** Banner-level server/transport error (empty when none). */
  serverError: string;
  /** The created org id on success (null otherwise). */
  orgId: string | null;
}

/** The initial (untouched) finish-submission state. */
export function initialSubmitState(): OnboardingSubmitState {
  return { status: 'idle', fieldErrors: {}, serverError: '', orgId: null };
}

/**
 * Minimal slice of the rest-client the wizard needs — declared structurally so
 * the VM stays decoupled and trivially mockable in unit tests.
 */
export interface OnboardingApi {
  createOrg(data: {
    name: string;
    slug: string;
    plan?: string;
  }): Promise<{ id: string; name: string; slug: string; plan: string; createdAt: string }>;
  inviteMembers(
    orgId: string,
    data: { invitations: Array<{ email: string; role: string }> },
  ): Promise<{ message: string }>;
}

/** Extract a user-facing message from an unknown thrown error. */
export function onboardingErrorMessage(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message) return err.message;
  if (typeof err === 'string' && err.length > 0) return err;
  return fallback;
}

/**
 * Run the full finish submission: re-validate the org + any filled invites, then
 * create the org (which auto-creates its tenant) and send any invitations.
 * Returns the next submission state. Pure with respect to the injected `api`.
 */
export async function submitOnboarding(
  api: OnboardingApi,
  data: WizardData,
): Promise<OnboardingSubmitState> {
  // Re-validate the org (defence in depth — the wizard already gated step 1).
  const orgErrors = validateOrgForm(data.org);
  if (Object.keys(orgErrors).length > 0) {
    return { status: 'error', fieldErrors: orgErrors, serverError: '', orgId: null };
  }
  // Validate the invites that will actually be sent.
  const invites = nonEmptyInvites(data.invites);
  for (const entry of invites) {
    const errs = validateInviteEntry(entry);
    if (Object.keys(errs).length > 0) {
      return { status: 'error', fieldErrors: errs, serverError: '', orgId: null };
    }
  }
  try {
    const org = await api.createOrg({
      name: data.org.name,
      slug: data.org.slug,
      plan: data.plan,
    });
    if (invites.length > 0) {
      await api.inviteMembers(org.id, {
        invitations: invites.map(inv => ({ email: inv.email, role: inv.role })),
      });
    }
    return { status: 'success', fieldErrors: {}, serverError: '', orgId: org.id };
  } catch (err) {
    return {
      status: 'error',
      fieldErrors: {},
      serverError: onboardingErrorMessage(err, 'Something went wrong. Please try again.'),
      orgId: null,
    };
  }
}
