/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Auth ViewModel
 *
 * Pure validation logic for authentication forms. No framework dependencies --
 * consumed by SolidJS route components via simple function calls.
 */

// =============================================================================
// Types
// =============================================================================

/** Lifecycle state of an auth form submission. */
export type AuthFormState = 'idle' | 'submitting' | 'success' | 'error';

/** Shape of the sign-up form data. */
export interface SignUpFormData {
  email: string;
  name: string;
  password: string;
  confirmPassword: string;
  acceptTerms: boolean;
}

// =============================================================================
// Validation helpers
// =============================================================================

/**
 * Validates an email address.
 * @returns Error message string, or null when valid.
 */
export function validateEmail(email: string): string | null {
  if (!email.trim()) {
    return 'Email is required';
  }
  // Simple but practical regex: requires local@domain.tld
  const emailRegex = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
  if (!emailRegex.test(email)) {
    return 'Please enter a valid email address';
  }
  return null;
}

/**
 * Validates a password against minimum complexity requirements.
 * Rules: min 8 chars, at least 1 uppercase, 1 lowercase, 1 digit.
 * @returns Error message string, or null when valid.
 */
export function validatePassword(password: string): string | null {
  if (!password) {
    return 'Password is required';
  }
  if (password.length < 8) {
    return 'Password must be at least 8 characters';
  }
  if (!/[A-Z]/.test(password)) {
    return 'Password must contain at least one uppercase letter';
  }
  if (!/[a-z]/.test(password)) {
    return 'Password must contain at least one lowercase letter';
  }
  if (!/[0-9]/.test(password)) {
    return 'Password must contain at least one digit';
  }
  return null;
}

/**
 * Validates the full sign-up form.
 * @returns A record of field name to error message. Empty record means valid.
 */
export function validateSignUpForm(data: SignUpFormData): Record<string, string> {
  const errors: Record<string, string> = {};

  const nameError = !data.name.trim() ? 'Name is required' : null;
  if (nameError) errors['name'] = nameError;

  const emailError = validateEmail(data.email);
  if (emailError) errors['email'] = emailError;

  const passwordError = validatePassword(data.password);
  if (passwordError) errors['password'] = passwordError;

  if (data.password !== data.confirmPassword) {
    errors['confirmPassword'] = 'Passwords do not match';
  }

  if (!data.acceptTerms) {
    errors['acceptTerms'] = 'You must accept the terms and conditions';
  }

  return errors;
}

/**
 * Validates the sign-in form.
 * @returns A record of field name to error message. Empty record means valid.
 */
export function validateSignInForm(data: {
  email: string;
  password: string;
}): Record<string, string> {
  const errors: Record<string, string> = {};

  const emailError = validateEmail(data.email);
  if (emailError) errors['email'] = emailError;

  if (!data.password) {
    errors['password'] = 'Password is required';
  }

  return errors;
}

/**
 * Estimates password strength based on length and character variety.
 */
export function getPasswordStrength(password: string): 'weak' | 'fair' | 'strong' {
  if (!password || password.length < 8) return 'weak';

  let score = 0;
  if (password.length >= 8) score++;
  if (password.length >= 12) score++;
  if (/[A-Z]/.test(password)) score++;
  if (/[a-z]/.test(password)) score++;
  if (/[0-9]/.test(password)) score++;
  if (/[^A-Za-z0-9]/.test(password)) score++;

  if (score >= 5) return 'strong';
  if (score >= 3) return 'fair';
  return 'weak';
}

/** Validates the sign-up form and reports whether it can be submitted. */
export function isSignUpFormValid(data: SignUpFormData): boolean {
  return Object.keys(validateSignUpForm(data)).length === 0;
}

/** Validates the sign-in form and reports whether it can be submitted. */
export function isSignInFormValid(data: { email: string; password: string }): boolean {
  return Object.keys(validateSignInForm(data)).length === 0;
}

// =============================================================================
// Submission state machine + transport glue
// =============================================================================
//
// The auth pages drive a small explicit state machine around each network call.
// The transitions are kept as pure functions so the view layer only has to
// thread the result through a Solid signal — and so the milestone VM test
// `test_signin_form_state` can assert the loading/error/success transitions
// without a DOM.
//
// SECURITY: the browser sign-in path uses the COOKIE-SESSION model. The page
// posts `clientType: "browser"`; the server sets the `__Host-ah_session`
// (HttpOnly) + `__Host-ah_csrf` (JS-readable) cookies and returns ONLY the user
// identity. Browser JS therefore never holds a long-lived bearer token. The
// rest-client (`signinBrowser`) sends `credentials: 'include'` and echoes the
// CSRF token on mutating calls; this VM only owns the form/state logic.

/**
 * Minimal slice of the rest-client `ApiClient` the auth VM needs. Declared
 * structurally (not imported) so the VM stays decoupled and trivially mockable
 * in unit tests — any object with these methods works.
 */
export interface AuthApi {
  signup(data: {
    email: string;
    password: string;
    name: string;
  }): Promise<{ message: string; userId?: string }>;
  signinBrowser(data: {
    email: string;
    password: string;
  }): Promise<{ user: { id: string; email: string; name: string | null } }>;
  resetPassword(data: { email: string }): Promise<{ message: string }>;
  confirmResetPassword(data: { token: string; newPassword: string }): Promise<{ message: string }>;
  verifyEmail(token: string): Promise<{ message: string }>;
  acceptInvitation(token: string): Promise<{ message: string; orgId?: string }>;
}

/** Immutable snapshot of a form submission's lifecycle. */
export interface AuthSubmissionState<T = unknown> {
  /** Where the submission is in its lifecycle. */
  status: AuthFormState;
  /** Per-field validation errors (empty when the form is valid). */
  fieldErrors: Record<string, string>;
  /** A server/transport error message, shown as a banner. Empty when none. */
  serverError: string;
  /** Success copy / payload, populated on `success`. */
  result: T | null;
}

/** The initial (untouched) submission state. */
export function initialSubmissionState<T = unknown>(): AuthSubmissionState<T> {
  return { status: 'idle', fieldErrors: {}, serverError: '', result: null };
}

/** Transition: validation failed before any network call. */
export function withValidationErrors<T>(
  state: AuthSubmissionState<T>,
  fieldErrors: Record<string, string>,
): AuthSubmissionState<T> {
  return { ...state, status: 'error', fieldErrors, serverError: '' };
}

/** Transition: a request is now in flight (clears prior errors). */
export function toSubmitting<T>(state: AuthSubmissionState<T>): AuthSubmissionState<T> {
  return { ...state, status: 'submitting', fieldErrors: {}, serverError: '' };
}

/** Transition: the request succeeded with `result`. */
export function toSuccess<T>(state: AuthSubmissionState<T>, result: T): AuthSubmissionState<T> {
  return { ...state, status: 'success', serverError: '', result };
}

/** Transition: the request failed with a (human-readable) server error. */
export function toServerError<T>(
  state: AuthSubmissionState<T>,
  message: string,
): AuthSubmissionState<T> {
  return { ...state, status: 'error', serverError: message };
}

/** Extracts a user-facing message from an unknown thrown error. */
export function errorMessage(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message) {
    return err.message;
  }
  if (typeof err === 'string' && err.length > 0) {
    return err;
  }
  return fallback;
}

/**
 * Run the full sign-up submission: validate, then call the API. Returns the
 * next submission state. Pure with respect to the injected `api` — the view
 * stores the returned state in a signal.
 */
export async function submitSignUp(
  api: AuthApi,
  form: SignUpFormData,
): Promise<AuthSubmissionState<{ message: string; userId?: string }>> {
  const errors = validateSignUpForm(form);
  if (Object.keys(errors).length > 0) {
    return withValidationErrors(initialSubmissionState(), errors);
  }
  try {
    const res = await api.signup({
      email: form.email,
      password: form.password,
      name: form.name,
    });
    return toSuccess(toSubmitting(initialSubmissionState()), res);
  } catch (err) {
    return toServerError(
      toSubmitting(initialSubmissionState()),
      errorMessage(err, 'Sign up failed. Please try again.'),
    );
  }
}

/**
 * Run the full browser sign-in submission (cookie-session model). On success
 * the credentials live only in `__Host-` cookies; the result carries the user
 * identity for the UI to greet, never a token.
 */
export async function submitSignIn(
  api: AuthApi,
  form: { email: string; password: string },
): Promise<AuthSubmissionState<{ user: { id: string; email: string; name: string | null } }>> {
  const errors = validateSignInForm(form);
  if (Object.keys(errors).length > 0) {
    return withValidationErrors(initialSubmissionState(), errors);
  }
  try {
    const res = await api.signinBrowser({ email: form.email, password: form.password });
    return toSuccess(toSubmitting(initialSubmissionState()), res);
  } catch (err) {
    return toServerError(
      toSubmitting(initialSubmissionState()),
      errorMessage(err, 'Sign in failed. Please check your credentials.'),
    );
  }
}

/** Run a "request a password-reset link" submission. */
export async function submitResetRequest(
  api: AuthApi,
  email: string,
): Promise<AuthSubmissionState<{ message: string }>> {
  const emailError = validateEmail(email);
  if (emailError) {
    return withValidationErrors(initialSubmissionState(), { email: emailError });
  }
  try {
    const res = await api.resetPassword({ email });
    return toSuccess(toSubmitting(initialSubmissionState()), res);
  } catch (err) {
    return toServerError(
      toSubmitting(initialSubmissionState()),
      errorMessage(err, 'Request failed. Please try again.'),
    );
  }
}

/** Run a "confirm new password with token" submission. */
export async function submitResetConfirm(
  api: AuthApi,
  form: { token: string; newPassword: string; confirmPassword: string },
): Promise<AuthSubmissionState<{ message: string }>> {
  const errors: Record<string, string> = {};
  const pwError = validatePassword(form.newPassword);
  if (pwError) errors['newPassword'] = pwError;
  if (form.newPassword !== form.confirmPassword) {
    errors['confirmPassword'] = 'Passwords do not match';
  }
  if (!form.token) {
    errors['token'] = 'This reset link is invalid or has expired';
  }
  if (Object.keys(errors).length > 0) {
    return withValidationErrors(initialSubmissionState(), errors);
  }
  try {
    const res = await api.confirmResetPassword({
      token: form.token,
      newPassword: form.newPassword,
    });
    return toSuccess(toSubmitting(initialSubmissionState()), res);
  } catch (err) {
    return toServerError(
      toSubmitting(initialSubmissionState()),
      errorMessage(err, 'Reset failed. The link may have expired.'),
    );
  }
}

/** Run an email-verification submission (token from the email link). */
export async function submitVerifyEmail(
  api: AuthApi,
  token: string,
): Promise<AuthSubmissionState<{ message: string }>> {
  if (!token) {
    return withValidationErrors(initialSubmissionState(), {
      token: 'No verification token found. Please use the link from your email.',
    });
  }
  try {
    const res = await api.verifyEmail(token);
    return toSuccess(toSubmitting(initialSubmissionState()), res);
  } catch (err) {
    return toServerError(
      toSubmitting(initialSubmissionState()),
      errorMessage(err, 'Verification failed. The link may have expired.'),
    );
  }
}

/** Run an invitation-acceptance submission (token from the invite link). */
export async function submitAcceptInvitation(
  api: AuthApi,
  token: string,
): Promise<AuthSubmissionState<{ message: string; orgId?: string }>> {
  if (!token) {
    return withValidationErrors(initialSubmissionState(), {
      token: 'This invitation link is invalid.',
    });
  }
  try {
    const res = await api.acceptInvitation(token);
    return toSuccess(toSubmitting(initialSubmissionState()), res);
  } catch (err) {
    return toServerError(
      toSubmitting(initialSubmissionState()),
      errorMessage(err, 'Could not accept the invitation. It may have expired.'),
    );
  }
}

// =============================================================================
// OAuth
// =============================================================================

/** OAuth providers offered on the auth pages (M1 backend: GitHub/Google/Apple/Microsoft). */
export type OAuthProviderSlug = 'github' | 'google' | 'apple' | 'microsoft';

/** Human label for an OAuth provider button. */
export interface OAuthProviderInfo {
  slug: OAuthProviderSlug;
  label: string;
}

/** The OAuth providers rendered as sign-in buttons, in display order. */
export const OAUTH_PROVIDERS: readonly OAuthProviderInfo[] = [
  { slug: 'github', label: 'Continue with GitHub' },
  { slug: 'google', label: 'Continue with Google' },
  { slug: 'microsoft', label: 'Continue with Microsoft' },
  { slug: 'apple', label: 'Continue with Apple' },
] as const;

/**
 * Build the OAuth start URL the browser navigates to. The server mints a
 * single-use `state`, redirects to the provider, and (after the callback)
 * issues a `__Host-` browser session — the browser never touches provider
 * tokens. `apiBase` defaults to the WebUI's `/api/v1`.
 */
export function oauthStartUrl(provider: OAuthProviderSlug, apiBase = '/api/v1'): string {
  const base = apiBase.replace(/\/$/, '');
  return `${base}/auth/oauth/${provider}/start`;
}
