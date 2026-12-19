// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Step-up and the data-source audit view (SDS6).
 *
 * The daemon budgets, masks and audits every history read
 * (`specs/Sensitive-Data-Sources.md` § "Step-up, budgets, masking and audit
 * as implemented (SDS6)"). When a read needs a step-up, because the read
 * budget is spent or the history is `human-access = "step-up"`, the daemon
 * answers `403` with the problem type `…/errors/step-up-required` and lists
 * the methods this user can step up with in `errors.stepUpMethods`. The WebUI
 * turns that into a prompt, posts the proof to `POST /api/v1/auth/step-up`,
 * and reads again.
 *
 * Every request here is same-origin with the WebUI's session cookie, so the
 * browser sends `Sec-Fetch-Site: same-origin`, which the daemon requires for
 * a cookie on a state-changing request.
 */

import { format, t } from '@agent-harbor/webui-shared/l10n';

/** The problem type of a read that needs a step-up. */
export const STEP_UP_REQUIRED_PROBLEM = 'https://docs.example.com/errors/step-up-required';
/** The problem type of a step-up that did not verify. */
export const STEP_UP_FAILED_PROBLEM = 'https://docs.example.com/errors/step-up-failed';
/** The problem type of step-up refused after repeated failures. */
export const STEP_UP_LOCKED_OUT_PROBLEM = 'https://docs.example.com/errors/step-up-locked-out';

/** A step-up method the daemon offers. */
export type StepUpMethod = 'os-user-presence' | 'passkey' | 'history-passphrase';

const KNOWN_METHODS: readonly StepUpMethod[] = [
  'os-user-presence',
  'passkey',
  'history-passphrase',
];

/** What a refused read asks for. */
export interface StepUpRequirement {
  /** The methods usable now; empty when none is set up. */
  methods: StepUpMethod[];
  /** The daemon's explanation, shown to the user. */
  detail: string;
}

interface ProblemBody {
  type?: unknown;
  detail?: unknown;
  errors?: { stepUpMethods?: unknown } | null;
}

/**
 * The step-up a response asks for, or `null` when it is not a step-up
 * refusal. Reads the body of a clone, so the caller may still read it.
 */
export async function stepUpRequirement(response: Response): Promise<StepUpRequirement | null> {
  if (response.status !== 403) return null;
  let body: ProblemBody | null;
  try {
    body = (await response.clone().json()) as ProblemBody | null;
  } catch {
    return null;
  }
  if (body?.type !== STEP_UP_REQUIRED_PROBLEM) return null;
  const listed = Array.isArray(body.errors?.stepUpMethods) ? body.errors.stepUpMethods : [];
  const methods = listed.filter((m): m is StepUpMethod =>
    KNOWN_METHODS.includes(m as StepUpMethod),
  );
  return { methods, detail: typeof body.detail === 'string' ? body.detail : '' };
}

/** The outcome of a step-up attempt. */
export type StepUpResult =
  | { ok: true; method: StepUpMethod; expiresAt: string }
  | { ok: false; reason: string; lockedOut: boolean };

async function stepUpFailure(response: Response): Promise<StepUpResult> {
  let body: ProblemBody | null = null;
  try {
    body = (await response.json()) as ProblemBody | null;
  } catch {
    body = null;
  }
  const status = response.status;
  const detail =
    typeof body?.detail === 'string'
      ? body.detail
      : format(t({ comment: 'status: the HTTP status code' })`the daemon answered ${status}`);
  return { ok: false, reason: detail, lockedOut: body?.type === STEP_UP_LOCKED_OUT_PROBLEM };
}

async function postStepUp(
  fetcher: typeof fetch,
  body: Record<string, unknown>,
): Promise<StepUpResult> {
  const response = await fetcher('/api/v1/auth/step-up', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
    credentials: 'same-origin',
  });
  if (!response.ok) return stepUpFailure(response);
  const data = (await response.json()) as { grant?: { method?: unknown; expiresAt?: unknown } };
  return {
    ok: true,
    method: (data.grant?.method as StepUpMethod) ?? (body['method'] as StepUpMethod),
    expiresAt: typeof data.grant?.expiresAt === 'string' ? data.grant.expiresAt : '',
  };
}

/** Step up with the history passphrase. The passphrase goes in the body only. */
export function stepUpWithPassphrase(
  passphrase: string,
  fetcher: typeof fetch = fetch,
): Promise<StepUpResult> {
  return postStepUp(fetcher, { method: 'history-passphrase', passphrase });
}

/** Step up with the OS prompt the daemon shows (Touch ID, Windows Hello). */
export function stepUpWithOsPresence(fetcher: typeof fetch = fetch): Promise<StepUpResult> {
  return postStepUp(fetcher, { method: 'os-user-presence' });
}

/** Base64url without padding, as WebAuthn and the daemon use it. */
export function toBase64Url(bytes: ArrayBuffer | Uint8Array): string {
  const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  let binary = '';
  for (const byte of view) binary += String.fromCharCode(byte);
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/** Decode base64url (with or without padding). */
export function fromBase64Url(text: string): Uint8Array<ArrayBuffer> {
  const base64 = text.replace(/-/g, '+').replace(/_/g, '/');
  const padded = base64 + '='.repeat((4 - (base64.length % 4)) % 4);
  const binary = atob(padded);
  const out = new Uint8Array(new ArrayBuffer(binary.length));
  for (let i = 0; i < binary.length; i++) out[i] = binary.charCodeAt(i);
  return out;
}

interface PasskeyChallenge {
  challengeId: string;
  challenge: string;
  rpId: string;
  allowCredentials: string[];
}

/**
 * Step up with a registered passkey: ask the daemon for a challenge, have the
 * browser's authenticator sign it, and post the assertion. Needs a WebUI
 * opened at `http://localhost:<port>`: an IP address cannot be a WebAuthn
 * relying party.
 */
export async function stepUpWithPasskey(
  fetcher: typeof fetch = fetch,
  credentials: CredentialsContainer | undefined = globalThis.navigator?.credentials,
): Promise<StepUpResult> {
  if (!credentials) {
    return { ok: false, reason: format(t`this browser has no passkey support`), lockedOut: false };
  }
  const challengeResponse = await fetcher('/api/v1/auth/step-up/passkey/challenge', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ purpose: 'step-up' }),
    credentials: 'same-origin',
  });
  if (!challengeResponse.ok) return stepUpFailure(challengeResponse);
  const issued = (await challengeResponse.json()) as PasskeyChallenge;
  let assertion: PublicKeyCredential | null;
  try {
    assertion = (await credentials.get({
      publicKey: {
        challenge: fromBase64Url(issued.challenge),
        rpId: issued.rpId,
        allowCredentials: issued.allowCredentials.map(id => ({
          type: 'public-key' as const,
          id: fromBase64Url(id),
        })),
        userVerification: 'preferred',
        timeout: 120_000,
      },
    })) as PublicKeyCredential | null;
  } catch (error) {
    const detail = String(error);
    return {
      ok: false,
      reason: format(
        t({
          comment: 'detail: the error the browser reported, verbatim',
        })`the passkey prompt failed: ${detail}`,
      ),
      lockedOut: false,
    };
  }
  if (!assertion) return { ok: false, reason: format(t`no passkey was used`), lockedOut: false };
  const response = assertion.response as AuthenticatorAssertionResponse;
  return postStepUp(fetcher, {
    method: 'passkey',
    challengeId: issued.challengeId,
    assertion: {
      credentialId: toBase64Url(assertion.rawId),
      authenticatorData: toBase64Url(response.authenticatorData),
      clientDataJson: new TextDecoder().decode(response.clientDataJSON),
      signature: toBase64Url(response.signature),
    },
  });
}

/** One record of `GET /api/v1/audit/data-sources`. */
export interface DataSourceAuditRecord {
  seq: number;
  decidedAt: string;
  verb: string;
  decision: 'allow' | 'deny';
  reason: string;
  resource?: string;
  detail: {
    principal?: { kind?: string; sessionId?: string; credential?: string };
    read?: string;
    itemCount?: number;
    bytes?: number;
    masked?: number;
    maskingLifted?: boolean;
    method?: string;
    grant?: { method?: string } | null;
  } | null;
}

/** `GET /api/v1/audit/data-sources`. */
export interface DataSourceAuditListing {
  records: DataSourceAuditRecord[];
  chain?: { verified: boolean; brokenAt?: string };
}

/** Fetch the audit listing, verifying the chain. `null` when it cannot be read. */
export async function fetchDataSourceAudit(
  limit = 200,
  fetcher: typeof fetch = fetch,
): Promise<DataSourceAuditListing | null> {
  try {
    const response = await fetcher(
      `/api/v1/audit/data-sources?limit=${encodeURIComponent(String(limit))}&verify=true`,
      { credentials: 'same-origin' },
    );
    if (!response.ok) return null;
    const data = (await response.json()) as DataSourceAuditListing;
    return Array.isArray(data?.records) ? data : null;
  } catch {
    return null;
  }
}

/** Who a record names, for display: `human-ui:0a1b…`, `agent-session:<id>`. */
export function auditPrincipalLabel(record: DataSourceAuditRecord): string {
  const principal = record.detail?.principal;
  if (!principal?.kind) return '-';
  if (principal.sessionId) return `${principal.kind}:${principal.sessionId}`;
  if (principal.credential) return `${principal.kind}:${principal.credential}`;
  return principal.kind;
}

/** A human-readable label for a step-up method. */
export function stepUpMethodLabel(method: StepUpMethod): string {
  switch (method) {
    case 'os-user-presence':
      return format(t`Confirm on this computer (Touch ID, password or Windows Hello)`);
    case 'passkey':
      return format(t`Use a passkey`);
    case 'history-passphrase':
      return format(t`History passphrase`);
  }
}
