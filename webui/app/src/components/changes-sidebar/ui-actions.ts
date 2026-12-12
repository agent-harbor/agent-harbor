/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The UI action service (specs/UI-Actions-On-Session-Files.md): what the
 * operator changes through a control — a feature's priority or status, an
 * AREQ's approval, rejection or rewording — is applied to the file in the
 * session's workspace by the process that holds the session, as a structural
 * edit checked against what the operator saw. One interface, one set of
 * outcomes, whatever the route: the live client posts feature actions to
 * `POST /api/v1/sessions/{id}/file-actions` and AREQ actions to the AREQ
 * routes; Storybook and the tests inject the stand-in
 * (`stand-ins/ui-actions.ts`). Comments are not actions (UIA-AREQ9).
 */

import type { FeatureEditField } from '@agent-harbor/webui-shared/viewmodel/feature-catalog-vm';

import type { Areq, AreqStage } from './changes-api.js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

/** What the operator read of an AREQ card: the expected value of an AREQ action. */
export interface AreqExpectation {
  stage: AreqStage;
  title: string;
  text: string;
}

export type UiAction =
  | {
      kind: 'feature.set';
      sessionId: string;
      /** The feature file, workspace-relative. */
      path: string;
      featureId: string;
      field: FeatureEditField;
      /** The value as the operator saw it (`null`: the property was absent). */
      from: string | null;
      to: string | null;
    }
  | {
      kind: 'areq.approve';
      key: string;
      expect: AreqExpectation;
      reworded?: { title?: string; text?: string };
    }
  | { kind: 'areq.reject'; key: string; expect: AreqExpectation; reason?: string }
  | {
      kind: 'areq.reword';
      key: string;
      expect: AreqExpectation;
      patch: { title?: string; text?: string };
    };

export interface UiActionRequest {
  action: UiAction;
  /** `sha256:<hex>` of the file as the operator read it, when known (UIA-AREQ3). */
  baseVersion?: string;
  /** One per operator intent; reused by a retry of that intent (UIA-AREQ11). */
  idempotencyKey: string;
}

/** How the session's agent was told (UIA-AREQ7). */
export interface AgentNotice {
  notification: 'queued' | 'not_running';
  monitorAttached?: boolean;
}

export type UiActionOutcome =
  | {
      state: 'applied';
      actionId?: string;
      /** The file's version after the edit. */
      version?: string;
      /** The file had changed, but not the target: the edit was applied on top. */
      rebased: boolean;
      /** The target already held the new value. */
      noop: boolean;
      agent?: AgentNotice;
      /** The AREQ after the action (AREQ routes). */
      areq?: Areq;
    }
  | {
      state: 'conflict';
      reason: 'base_mismatch' | 'target_missing';
      message: string;
      /** What the file holds now. */
      current: { value?: string | null; version?: string | null; areq?: Areq };
    }
  | {
      /** Nothing was changed: the holder could not be reached, or the file was busy. */
      state: 'unreachable';
      reason: 'executor_unreachable' | 'file_busy';
      message: string;
      retryAfterSeconds?: number;
    }
  | {
      /** The holder got it but did not answer: retry with the same key. */
      state: 'unknown';
      message: string;
    }
  | {
      state: 'refused';
      reason: string;
      message: string;
    };

export interface UiActionsApi {
  apply(request: UiActionRequest): Promise<UiActionOutcome>;
}

/** A fresh idempotency key: one per operator intent. */
export function newIdempotencyKey(): string {
  const c = globalThis.crypto as Crypto | undefined;
  if (c && typeof c.randomUUID === 'function') return c.randomUUID();
  return `ui-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`;
}

/**
 * A file's version as the holder computes it: `sha256:<hex>` of its UTF-8
 * bytes. `undefined` where WebCrypto is unavailable (an insecure origin): the
 * action is then checked on its target's expected value alone.
 */
export async function contentVersion(text: string): Promise<string | undefined> {
  const subtle = (globalThis.crypto as Crypto | undefined)?.subtle;
  if (!subtle) return undefined;
  try {
    const digest = await subtle.digest('SHA-256', new TextEncoder().encode(text));
    const hex = [...new Uint8Array(digest)].map(b => b.toString(16).padStart(2, '0')).join('');
    return `sha256:${hex}`;
  } catch {
    return undefined;
  }
}

/** The expected value of an AREQ action: the card as the operator read it. */
export function areqExpectation(areq: Areq): AreqExpectation {
  return { stage: areq.stage, title: areq.title, text: areq.text };
}

// =============================================================================
// The live client
// =============================================================================

type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

interface ProblemBody {
  code?: string;
  detail?: string;
  title?: string;
  current?: { value?: string | null; version?: string | null; areq?: Areq };
  retryAfterSeconds?: number;
  via?: string;
}

/** Why a session's machine was not reached, by the server's `via`; any other: the executor's. */
function unreachableMessage(via: string | undefined): string {
  return via === 'origin'
    ? format(t`The computer this session runs on is not connected. Nothing was changed.`)
    : format(t`The machine running this session cannot be reached. Nothing was changed.`);
}

/** Maps one route's answer onto the outcomes (UIA-AREQ3, UIA-AREQ8, the REST error table). */
export async function outcomeOfResponse(response: Response): Promise<UiActionOutcome> {
  let body: unknown;
  try {
    body = await response.json();
  } catch {
    body = undefined;
  }
  if (response.ok) {
    const b = (body ?? {}) as Record<string, unknown>;
    const isAreq = typeof b['key'] === 'string' && typeof b['stage'] === 'string';
    return {
      state: 'applied',
      ...(typeof b['actionId'] === 'string' ? { actionId: b['actionId'] } : {}),
      ...(typeof b['version'] === 'string' ? { version: b['version'] } : {}),
      rebased: b['rebased'] === true,
      noop: b['noop'] === true,
      ...(b['agent'] && typeof b['agent'] === 'object' ? { agent: b['agent'] as AgentNotice } : {}),
      ...(isAreq ? { areq: body as Areq } : {}),
    };
  }
  const p = (body && typeof body === 'object' ? body : {}) as ProblemBody;
  const code = p.code ?? '';
  // The server's own explanation (its English, § WebUI "Server text"), else ours.
  const status = response.status;
  const detail =
    p.detail ??
    p.title ??
    format(t({ comment: 'status: an HTTP status code' })`The server answered ${status}.`);
  if (response.status === 409 && (code === 'base_mismatch' || code === 'target_missing')) {
    return { state: 'conflict', reason: code, message: detail, current: p.current ?? {} };
  }
  // An AREQ route's older 409 (not proposed any more) is a conflict too.
  if (response.status === 409) {
    return {
      state: 'conflict',
      reason: 'base_mismatch',
      message: detail,
      current: p.current ?? {},
    };
  }
  if (response.status === 503) {
    const retryHeader = Number(response.headers.get('Retry-After'));
    const retryAfterSeconds =
      p.retryAfterSeconds ??
      (Number.isFinite(retryHeader) && retryHeader > 0 ? retryHeader : undefined);
    if (code === 'file_busy') {
      return {
        state: 'unreachable',
        reason: 'file_busy',
        message: format(
          t`The agent is writing this file right now. Nothing was changed; try again.`,
        ),
        ...(retryAfterSeconds !== undefined ? { retryAfterSeconds } : {}),
      };
    }
    return {
      state: 'unreachable',
      reason: 'executor_unreachable',
      message: unreachableMessage(p.via),
      ...(retryAfterSeconds !== undefined ? { retryAfterSeconds } : {}),
    };
  }
  if (response.status === 504) {
    return {
      state: 'unknown',
      message: format(
        t`The session’s machine did not answer in time: the change may or may not have been made. Retrying is safe.`,
      ),
    };
  }
  return { state: 'refused', reason: code || String(response.status), message: detail };
}

function routeOf(action: UiAction): { method: string; path: string; body: unknown } {
  const areqPath = (key: string) => `/api/v1/areqs/${encodeURIComponent(key)}`;
  switch (action.kind) {
    case 'feature.set':
      return {
        method: 'POST',
        path: `/api/v1/sessions/${encodeURIComponent(action.sessionId)}/file-actions`,
        body: {
          path: action.path,
          action: {
            kind: action.kind,
            featureId: action.featureId,
            field: action.field,
            from: action.from,
            to: action.to,
          },
        },
      };
    case 'areq.approve':
      return {
        method: 'POST',
        path: `${areqPath(action.key)}/approve`,
        body: { ...(action.reworded ?? {}), expect: action.expect },
      };
    case 'areq.reject':
      return {
        method: 'POST',
        path: `${areqPath(action.key)}/reject`,
        body: { ...(action.reason ? { reason: action.reason } : {}), expect: action.expect },
      };
    case 'areq.reword':
      return {
        method: 'PATCH',
        path: areqPath(action.key),
        body: { ...action.patch, expect: action.expect },
      };
  }
}

/** The real client: `fetch` against the REST server. */
export function createHttpUiActionsApi(options?: {
  baseUrl?: string;
  fetchImpl?: FetchLike;
  headers?: () => Record<string, string>;
}): UiActionsApi {
  const base = options?.baseUrl ?? '';
  const doFetch: FetchLike = options?.fetchImpl ?? ((input, init) => fetch(input, init));
  return {
    apply: async request => {
      const route = routeOf(request.action);
      const body =
        request.baseVersion && request.action.kind === 'feature.set'
          ? { ...(route.body as object), baseVersion: request.baseVersion }
          : route.body;
      let response: Response;
      try {
        response = await doFetch(`${base}${route.path}`, {
          method: route.method,
          credentials: 'include',
          headers: {
            Accept: 'application/json',
            'Content-Type': 'application/json',
            'Idempotency-Key': request.idempotencyKey,
            ...(options?.headers?.() ?? {}),
          },
          body: JSON.stringify(body),
        });
      } catch (error) {
        // The request may have left before the connection failed: unknown, retry with the key.
        const reason = error instanceof Error ? error.message : String(error);
        return {
          state: 'unknown',
          message: format(
            t({
              comment: 'reason: the network error, as reported',
            })`The server could not be reached (${reason}). The change may not have been made; retrying is safe.`,
          ),
        };
      }
      return outcomeOfResponse(response);
    },
  };
}
