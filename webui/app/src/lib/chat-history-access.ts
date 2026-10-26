// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Whether a history response means "this WebUI is not signed in".
 *
 * Since SDS5 the daemon's data endpoints (`/api/v1/chat-history/*`) refuse a
 * caller without a data credential with `401` and the problem type
 * `…/errors/data-auth-required`, and name the credentials they accept in
 * `WWW-Authenticate` (`specs/Sensitive-Data-Sources.md` § "Daemon
 * authentication as implemented (SDS5)"). A browser signs in through the
 * one-time link `ah webui --open` opens, so the sidebar tells the user to run
 * it instead of showing an empty history that looks like "no history".
 */

/** The problem type of a data endpoint's refusal of an unauthenticated caller. */
export const DATA_AUTH_REQUIRED_PROBLEM = 'https://docs.example.com/errors/data-auth-required';

/** The `WWW-Authenticate` challenge of the UI credential. */
const UI_TOKEN_CHALLENGE = 'AhUiToken';

/** The command that opens a signed-in WebUI, shown to the user. */
export const SIGN_IN_COMMAND = 'ah webui --open';

/**
 * Whether an error the REST client threw (`ApiClientError`, carrying `status`
 * and the parsed problem as `apiError`) is a data endpoint's refusal of a
 * caller that is not signed in. The account limits dashboard uses it, since it
 * reads through the client rather than `fetch` (AL5). Structural rather than
 * `instanceof`, so it holds across module boundaries.
 */
export function isSignInRequiredError(error: unknown): boolean {
  if (typeof error !== 'object' || error === null) return false;
  const { status, apiError } = error as { status?: unknown; apiError?: { type?: unknown } };
  return status === 401 && apiError?.type === DATA_AUTH_REQUIRED_PROBLEM;
}

/**
 * Whether `response` is a data endpoint's refusal of a caller that is not
 * signed in. Reads the body of a clone, so the caller may still read it.
 * Any other failure (a `503` when no history key is available, a network
 * error, a `401` from something else) is not a sign-in problem.
 */
export async function isSignInRequired(response: Response): Promise<boolean> {
  if (response.status !== 401) return false;
  const challenge = response.headers.get('www-authenticate') ?? '';
  if (challenge.split(',').some(scheme => scheme.trim() === UI_TOKEN_CHALLENGE)) {
    return true;
  }
  try {
    const body = (await response.clone().json()) as { type?: unknown } | null;
    return body?.type === DATA_AUTH_REQUIRED_PROBLEM;
  } catch {
    return false;
  }
}
