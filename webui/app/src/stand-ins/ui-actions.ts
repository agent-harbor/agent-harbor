/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The UI action service's stand-in (specs/UI-Actions-On-Session-Files.md):
 * plays the session's holder over the stand-in workspace's files and AREQ
 * ledger. It applies `feature.set` with the same structural drawer edit the
 * holder makes (`setFeatureProperty`) and decides by UIA-AREQ3 — the base
 * version, else the target's expected value — so its races are the real
 * ones, simulated: an agent that wrote the same field meanwhile (a base
 * mismatch) or another one (a rebase), an unreachable executor, and a
 * request the holder applied but never answered.
 */

import {
  readFeatureProperty,
  setFeatureProperty,
  type FeatureEditField,
} from '@agent-harbor/webui-shared/viewmodel/feature-catalog-vm';

import type { Areq } from '../components/changes-sidebar/changes-api.js';
import {
  contentVersion,
  type UiAction,
  type UiActionOutcome,
  type UiActionRequest,
  type UiActionsApi,
} from '../components/changes-sidebar/ui-actions.js';

export interface StandInUiActionsOptions {
  /**
   * The sessions' workspace files by session id, then path (the same object
   * `readFile` serves): applied edits are written here.
   */
  files?: Record<string, Record<string, string>>;
  /** The ledger AREQ actions act on (the same array `listAreqs` serves). */
  areqs?: Areq[];
  /**
   * An agent's writes made between the operator's read and their edit, by
   * feature id: written to the feature's file just before the first action on
   * that feature. The same field is a conflict; another field is a rebase.
   */
  agentEdits?: Record<string, Partial<Record<FeatureEditField, string>>>;
  /** An agent's rewording of an AREQ card, applied before the first action on it. */
  areqDrift?: Record<string, { title?: string; text?: string }>;
  /**
   * The holder cannot be reached: `true` for every action, a number for the
   * first that many actions (a reconnect), AREQ keys for those cards' holders.
   */
  unreachable?: boolean | number | readonly string[];
  /** The first that many actions are applied but not answered (`504`, outcome unknown). */
  unanswered?: number;
  /** Simulated latency per action, in ms (default 0). */
  latencyMs?: number;
}

export interface StandInUiActions extends UiActionsApi {
  /** Test hook: every request and its outcome, in order. */
  readonly log: { request: UiActionRequest; outcome: UiActionOutcome }[];
  /** Test hook: the `operator.edited` summaries the session's agent would read (UIA-AREQ7). */
  readonly notifications: string[];
}

const normalize = (text: string) => text.replace(/\s+/g, ' ').trim();

const FIELD_KEY: Record<FeatureEditField, string> = { priority: 'priority', status: 'status' };

export function createStandInUiActions(options: StandInUiActionsOptions = {}): StandInUiActions {
  const files = options.files ?? {};
  const areqs = options.areqs ?? [];
  // Each simulated write happens once, before the first action on its target.
  const agentEdits = new Map(Object.entries(structuredClone(options.agentEdits ?? {})));
  const areqDrift = new Map(Object.entries(structuredClone(options.areqDrift ?? {})));
  const answered = new Map<string, UiActionOutcome>();
  const log: StandInUiActions['log'] = [];
  const notifications: string[] = [];
  let calls = 0;
  let unanswered = options.unanswered ?? 0;
  let actionSeq = 0;

  const delay = <T>(value: T): Promise<T> =>
    options.latencyMs
      ? new Promise(resolve => setTimeout(() => resolve(value), options.latencyMs))
      : Promise.resolve(value);

  function unreachableFor(action: UiAction): boolean {
    const u = options.unreachable;
    if (u === true) return true;
    if (typeof u === 'number') return calls <= u;
    if (Array.isArray(u)) return action.kind !== 'feature.set' && u.includes(action.key);
    return false;
  }

  async function applyFeature(
    action: Extract<UiAction, { kind: 'feature.set' }>,
    baseVersion: string | undefined,
  ): Promise<UiActionOutcome> {
    const workspace = files[action.sessionId];
    let text = workspace?.[action.path];
    if (!workspace || text === undefined) {
      return {
        state: 'conflict',
        reason: 'target_missing',
        message: `${action.path} is no longer in the session’s workspace.`,
        current: { version: null },
      };
    }
    // The agent wrote the file after the operator read it.
    const drift = agentEdits.get(action.featureId);
    if (drift) {
      agentEdits.delete(action.featureId);
      for (const [field, value] of Object.entries(drift)) {
        text = setFeatureProperty(text, FIELD_KEY[field as FeatureEditField], value) ?? text;
      }
      workspace[action.path] = text;
    }
    const version = await contentVersion(text);
    const value = readFeatureProperty(text, FIELD_KEY[action.field]);
    if (value === undefined) {
      return {
        state: 'conflict',
        reason: 'target_missing',
        message: `${action.path} has no Feature drawer any more.`,
        current: { version: version ?? null },
      };
    }
    const unchanged = baseVersion !== undefined && baseVersion === version;
    if (!unchanged && value === action.to) {
      return { state: 'applied', ...(version ? { version } : {}), rebased: false, noop: true };
    }
    if (!unchanged && value !== action.from) {
      return {
        state: 'conflict',
        reason: 'base_mismatch',
        message: `The file’s ${action.field} of ${action.featureId} is ${value ?? 'unset'}, not ${
          action.from ?? 'unset'
        } as your edit assumed.`,
        current: { value, version: version ?? null },
      };
    }
    const edited = setFeatureProperty(text, FIELD_KEY[action.field], action.to);
    if (edited === undefined) {
      return {
        state: 'conflict',
        reason: 'target_missing',
        message: `${action.path} has no Feature drawer any more.`,
        current: { version: version ?? null },
      };
    }
    workspace[action.path] = edited;
    notifications.push(
      `the operator edited ${action.path}: ${action.featureId} :${action.field}: ${
        action.from ?? 'unset'
      } → ${action.to ?? 'unset'}`,
    );
    const after = await contentVersion(edited);
    return {
      state: 'applied',
      actionId: `act-standin-${++actionSeq}`,
      ...(after ? { version: after } : {}),
      rebased: !unchanged && baseVersion !== undefined,
      noop: false,
      agent: { notification: 'queued', monitorAttached: true },
    };
  }

  function applyAreq(action: Exclude<UiAction, { kind: 'feature.set' }>): UiActionOutcome {
    const areq = areqs.find(a => a.key === action.key);
    if (!areq) {
      return {
        state: 'conflict',
        reason: 'target_missing',
        message: `${action.key} is no longer in its spec file.`,
        current: {},
      };
    }
    const drift = areqDrift.get(action.key);
    if (drift) {
      areqDrift.delete(action.key);
      if (drift.title !== undefined) areq.title = drift.title;
      if (drift.text !== undefined) areq.text = drift.text;
    }
    const e = action.expect;
    if (
      areq.stage !== e.stage ||
      normalize(areq.title) !== normalize(e.title) ||
      normalize(areq.text) !== normalize(e.text)
    ) {
      return {
        state: 'conflict',
        reason: 'base_mismatch',
        message:
          areq.stage !== e.stage
            ? `${areq.id ?? areq.key} is ${areq.stage} now.`
            : `${areq.id ?? areq.key} was reworded since you read it.`,
        current: { areq: structuredClone(areq) },
      };
    }
    const now = new Date().toISOString();
    if (action.kind === 'areq.approve') {
      if (action.reworded?.title) areq.title = action.reworded.title;
      if (action.reworded?.text) areq.text = action.reworded.text;
      areq.stage = 'approved';
      areq.stageSince = now;
      areq.approval = {
        at: now,
        landing: { state: 'pending', repo: areq.repo, via: 'session' },
      };
    } else if (action.kind === 'areq.reject') {
      areq.stage = 'rejected';
      areq.stageSince = now;
      areq.rejection = { at: now, ...(action.reason ? { reason: action.reason } : {}) };
    } else {
      if (action.patch.title !== undefined) areq.title = action.patch.title;
      if (action.patch.text !== undefined) areq.text = action.patch.text;
    }
    notifications.push(
      `the operator ${
        action.kind === 'areq.approve'
          ? 'approved'
          : action.kind === 'areq.reject'
            ? 'rejected'
            : 'reworded'
      } AREQ ${areq.id ?? areq.key}${areq.specPath ? ` in ${areq.specPath}` : ''}`,
    );
    return {
      state: 'applied',
      actionId: `act-standin-${++actionSeq}`,
      rebased: false,
      noop: false,
      agent: { notification: 'queued', monitorAttached: true },
      areq: structuredClone(areq),
    };
  }

  return {
    log,
    notifications,
    apply: async request => {
      calls += 1;
      const replay = answered.get(request.idempotencyKey);
      if (replay) {
        log.push({ request, outcome: replay });
        return delay(replay);
      }
      let outcome: UiActionOutcome;
      if (unreachableFor(request.action)) {
        outcome = {
          state: 'unreachable',
          reason: 'executor_unreachable',
          message: 'The machine running this session cannot be reached. Nothing was changed.',
          retryAfterSeconds: 5,
        };
      } else {
        outcome =
          request.action.kind === 'feature.set'
            ? await applyFeature(request.action, request.baseVersion)
            : applyAreq(request.action);
        // The holder's record: a replay with the key answers it (UIA-AREQ11).
        answered.set(request.idempotencyKey, outcome);
        if (outcome.state === 'applied' && unanswered > 0) {
          unanswered -= 1;
          outcome = {
            state: 'unknown',
            message:
              'The session’s machine did not answer in time: the change may or may not have been made. Retrying is safe.',
          };
        }
      }
      log.push({ request, outcome });
      return delay(outcome);
    },
  };
}
