/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Device Verification ViewModel
 *
 * State machine for the RFC 8628 device-flow approval page (the WebUI `/device`
 * verification VIEW). The human is already authenticated against the platform
 * (the page reuses the existing browser session / bearer token); here they
 * confirm the short `user_code` printed by the headless `ah login` device,
 * inspect the requesting device's name + key fingerprint, and either approve or
 * deny the pending authorization.
 *
 * On approval the already-trusted browser session calls
 * `POST /api/v1/auth/device/approve`; on denial it calls
 * `POST /api/v1/auth/device/deny`. Both endpoints are bearer-authenticated and
 * take a normalized `userCode`. See:
 *   - specs/Public/Platform-Login-and-Credential-Sync.md (M3 fused approval)
 *   - platform/crates/ah-platform-api/src/device_auth_handlers.rs (backend)
 *   - RFC 8628 §3.3 (user interaction) / §3.5 (error codes)
 *
 * No framework dependencies -- consumed by SolidJS route components via simple
 * function calls / a small reducer.
 */

// =============================================================================
// Types
// =============================================================================

/**
 * Lifecycle state of the verification page.
 *
 * - `idle`        — page mounted, waiting for the user to confirm the code.
 * - `submitting`  — an approve/deny request is in flight.
 * - `approved`    — the device was successfully approved.
 * - `denied`      — the device was successfully denied.
 * - `expired`     — the `user_code` no longer matches a pending authorization
 *                   (expired, already decided, or never existed).
 * - `error`       — a transport / unexpected error occurred; the user may retry.
 */
export type DeviceVerificationState =
  | 'idle'
  | 'submitting'
  | 'approved'
  | 'denied'
  | 'expired'
  | 'error';

/** Metadata about the device requesting authorization, shown for review. */
export interface RequestingDevice {
  /** Human-readable name supplied by the device at `POST /device/code`. */
  name: string;
  /**
   * Key fingerprint for out-of-band comparison (the M3 UMK-rewrap consent
   * panel shows this so the approver can verify which key they are trusting).
   */
  fingerprint: string;
}

/** Immutable snapshot of the verification VM rendered by the view. */
export interface DeviceVerificationModel {
  state: DeviceVerificationState;
  /** The code as entered/normalized by the user. */
  userCode: string;
  /** Device under review, once known. */
  device: RequestingDevice | null;
  /** Human-readable message for the current state (success or error copy). */
  message: string;
}

/** Action the user took on the verification page. */
export type DeviceDecision = 'approve' | 'deny';

/**
 * Minimal `fetch`-compatible signature. Injected so the VM stays
 * framework-agnostic and unit-testable without a real network.
 */
export type FetchLike = (
  input: string,
  init?: {
    method?: string;
    headers?: Record<string, string>;
    body?: string;
  },
) => Promise<{
  ok: boolean;
  status: number;
  json: () => Promise<unknown>;
}>;

/** Dependencies the decision submitter needs. */
export interface SubmitDecisionDeps {
  /** Injected fetch implementation (defaults to global `fetch`). */
  fetchImpl?: FetchLike;
  /**
   * Bearer token for the authenticated session. When omitted the caller is
   * relying on the browser to attach the session cookie / `Authorization`
   * header via credentials, which the view layer wires up.
   */
  bearerToken?: string;
  /** Override the API base path (defaults to `/api/v1`). */
  apiBase?: string;
}

/** Outcome of submitting a decision. */
export interface SubmitDecisionResult {
  state: DeviceVerificationState;
  message: string;
}

// =============================================================================
// Constants
// =============================================================================

/** Default REST base path, matching the rest of the WebUI client glue. */
const DEFAULT_API_BASE = '/api/v1';

/**
 * Unambiguous user-code alphabet, mirroring the server's
 * `USER_CODE_ALPHABET` (digits + uppercase, confusable glyphs removed).
 * Kept in sync with `device_auth_handlers.rs` so client-side validation
 * rejects the same characters the server would.
 */
const USER_CODE_ALPHABET = 'BCDFGHJKLMNPQRSTVWXZ';

/** Number of significant characters in a user code (excluding the separator). */
const USER_CODE_LEN = 8;

// =============================================================================
// User-code validation / normalization
// =============================================================================

/**
 * Normalize a user-entered code for comparison and transport: uppercase, strip
 * spaces and hyphens, then re-insert the canonical mid-string hyphen so it
 * matches what the server stored (e.g. `bcdf ghjk` -> `BCDF-GHJK`).
 *
 * Mirrors `normalize_user_code` in `device_auth_handlers.rs`.
 */
export function normalizeUserCode(input: string): string {
  const stripped = input.toUpperCase().replace(/[\s-]/g, '').slice(0, USER_CODE_LEN);
  if (stripped.length <= USER_CODE_LEN / 2) {
    return stripped;
  }
  const mid = USER_CODE_LEN / 2;
  return `${stripped.slice(0, mid)}-${stripped.slice(mid)}`;
}

/**
 * Validate a user-entered code without contacting the server. Catches obvious
 * typos (wrong length, characters outside the alphabet) before a round-trip.
 *
 * @returns An error message string, or null when the code is well-formed.
 */
export function validateUserCode(input: string): string | null {
  const stripped = input.toUpperCase().replace(/[\s-]/g, '');
  if (stripped.length === 0) {
    return 'Enter the code shown on your device';
  }
  if (stripped.length !== USER_CODE_LEN) {
    return `The code must be ${USER_CODE_LEN} characters`;
  }
  for (const ch of stripped) {
    if (!USER_CODE_ALPHABET.includes(ch)) {
      return 'The code contains an invalid character';
    }
  }
  return null;
}

// =============================================================================
// Endpoint resolution
// =============================================================================

/**
 * Returns the absolute endpoint path for a decision.
 *
 * @example endpointForDecision('approve') => '/api/v1/auth/device/approve'
 * @example endpointForDecision('deny', '/api') => '/api/auth/device/deny'
 */
export function endpointForDecision(
  decision: DeviceDecision,
  apiBase: string = DEFAULT_API_BASE,
): string {
  const base = apiBase.replace(/\/$/, '');
  return decision === 'approve' ? `${base}/auth/device/approve` : `${base}/auth/device/deny`;
}

// =============================================================================
// Error mapping
// =============================================================================

/**
 * Map an HTTP status + parsed error body to a terminal VM state and message.
 *
 * The backend returns:
 *   - 404 `{ error: "not_found" }` when no pending authorization matches the
 *     code (expired, already decided, or never existed) -> `expired`.
 *   - 400 `{ error: "expired_token" | "invalid_request" | ... }` for malformed
 *     requests / RFC 8628 polling states -> `expired` for expiry, else `error`.
 *   - 401 `{ error: "unauthorized" }` when the session token is missing/invalid
 *     -> `error` (the view redirects to sign-in).
 */
export function mapErrorResponse(
  status: number,
  body: { error?: string; error_description?: string; message?: string } | null,
): SubmitDecisionResult {
  const code = body?.error;
  const description = body?.error_description ?? body?.message;

  // No matching pending authorization, or it has expired/been decided.
  if (status === 404 || code === 'not_found' || code === 'expired_token') {
    return {
      state: 'expired',
      message:
        description ??
        'This code has expired or was already used. Restart the login on your device to get a fresh code.',
    };
  }

  if (status === 401 || code === 'unauthorized') {
    return {
      state: 'error',
      message:
        description ?? 'Your session has expired. Please sign in again to approve this device.',
    };
  }

  if (code === 'invalid_request' || status === 400) {
    return {
      state: 'error',
      message: description ?? 'That code does not look right. Check it and try again.',
    };
  }

  return {
    state: 'error',
    message: description ?? 'Something went wrong. Please try again.',
  };
}

// =============================================================================
// Decision submission
// =============================================================================

/**
 * Submit an approve/deny decision for a pending device authorization.
 *
 * Validates the code locally first, then POSTs `{ userCode }` to the matching
 * bearer-authenticated endpoint. Returns the terminal VM state + message; the
 * caller (view) transitions through `submitting` around this call.
 *
 * @param decision  'approve' or 'deny'.
 * @param rawUserCode  The code as typed by the user (any casing / separators).
 * @param deps  Injected fetch, bearer token, and API base.
 */
export async function submitDeviceDecision(
  decision: DeviceDecision,
  rawUserCode: string,
  deps: SubmitDecisionDeps = {},
): Promise<SubmitDecisionResult> {
  const validationError = validateUserCode(rawUserCode);
  if (validationError) {
    return { state: 'error', message: validationError };
  }

  const fetchImpl = deps.fetchImpl ?? (globalThis.fetch as unknown as FetchLike | undefined);
  if (!fetchImpl) {
    return { state: 'error', message: 'No network client available.' };
  }

  const userCode = normalizeUserCode(rawUserCode);
  const url = endpointForDecision(decision, deps.apiBase);

  const headers: Record<string, string> = {
    'Content-Type': 'application/json',
  };
  if (deps.bearerToken) {
    headers['Authorization'] = `Bearer ${deps.bearerToken}`;
  }

  let response: Awaited<ReturnType<FetchLike>>;
  try {
    response = await fetchImpl(url, {
      method: 'POST',
      headers,
      body: JSON.stringify({ userCode }),
    });
  } catch {
    // Network failure / fetch rejection -- transient, the user can retry.
    return {
      state: 'error',
      message: 'Could not reach the server. Check your connection and try again.',
    };
  }

  if (!response.ok) {
    const body = (await response.json().catch(() => null)) as {
      error?: string;
      error_description?: string;
      message?: string;
    } | null;
    return mapErrorResponse(response.status, body);
  }

  // 2xx -- the decision was recorded.
  if (decision === 'approve') {
    return { state: 'approved', message: 'Device approved. You can return to your device.' };
  }
  return { state: 'denied', message: 'Device denied. The login request was rejected.' };
}

// =============================================================================
// Pure reducer (optional convenience for the view's local state)
// =============================================================================

/** Construct the initial model for the verification page. */
export function initialModel(opts?: {
  userCode?: string;
  device?: RequestingDevice | null;
}): DeviceVerificationModel {
  return {
    state: 'idle',
    userCode: opts?.userCode ? normalizeUserCode(opts.userCode) : '',
    device: opts?.device ?? null,
    message: '',
  };
}

/** Whether the page is in a terminal state (no further action possible). */
export function isTerminal(state: DeviceVerificationState): boolean {
  return state === 'approved' || state === 'denied' || state === 'expired';
}
