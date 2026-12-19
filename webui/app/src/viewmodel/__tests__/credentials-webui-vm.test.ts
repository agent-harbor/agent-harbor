/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Credential-Automation M13 — viewmodel unit tests (test_credentials_webui_viewmodel).
 *
 * Pure unit tests for the credential-health viewmodel: urgency/expiry
 * formatting, per-executor grouping, the reset recommendation, and the
 * NEVER-RENDER-SECRET security invariant (the render/viewmodel path exposes no
 * seed/token/cookie bytes). No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import type { CredentialHealthView } from '@agent-harbor/rest-client';
import {
  urgencyRank,
  formatUrgency,
  worstUrgency,
  formatExpiry,
  expirySeverity,
  formatLastRefresh,
  groupCredentialsByAgent,
  recommendAction,
  getResetRecommendation,
  toCredentialRenderModel,
  SECRET_FIELD_PATTERN,
} from '@agent-harbor/webui-shared/viewmodel/credentials-vm';

// =============================================================================
// Fixtures
// =============================================================================

const NOW = new Date('2026-09-27T12:00:00Z');

function view(overrides: Partial<CredentialHealthView> = {}): CredentialHealthView {
  return {
    id: 'cred-1',
    account: 'work',
    agent: 'claude',
    kind: 'long-lived-issued-token',
    shared: true,
    executors: [
      {
        executor: null,
        urgency: 'none',
        health: 'healthy',
        expires_at: '2027-01-01T00:00:00Z',
        reactive_unauthorized: false,
      },
    ],
    ...overrides,
  };
}

// =============================================================================
// test_credentials_webui_viewmodel
// =============================================================================

describe('test_credentials_webui_viewmodel', () => {
  describe('urgency formatting', () => {
    it('ranks urgencies least → most urgent', () => {
      expect(urgencyRank('none')).toBeLessThan(urgencyRank('rotation-due'));
      expect(urgencyRank('rotation-due')).toBeLessThan(urgencyRank('expiry-re-login'));
      expect(urgencyRank('expiry-re-login')).toBeLessThan(urgencyRank('reactive-invalidation'));
    });

    it('projects each urgency to a label + semantic severity', () => {
      expect(formatUrgency('none')).toEqual({ label: 'Healthy', severity: 'ok' });
      expect(formatUrgency('rotation-due').severity).toBe('info');
      expect(formatUrgency('expiry-re-login').severity).toBe('warn');
      expect(formatUrgency('reactive-invalidation').severity).toBe('critical');
    });

    it('reduces a credential to its worst lineage urgency', () => {
      const cred = view({
        shared: false,
        executors: [
          { executor: 'a', urgency: 'none', health: 'healthy', reactive_unauthorized: false },
          {
            executor: 'b',
            urgency: 'reactive-invalidation',
            health: 'needs-attention',
            reactive_unauthorized: true,
          },
        ],
      });
      expect(worstUrgency(cred)).toBe('reactive-invalidation');
    });
  });

  describe('expiry formatting', () => {
    it('renders relative expiry strings', () => {
      expect(formatExpiry(undefined, NOW)).toBe('—');
      expect(formatExpiry('2026-09-27T11:00:00Z', NOW)).toBe('Expired');
      expect(formatExpiry('2026-09-27T12:20:00Z', NOW)).toBe('in 20m');
      expect(formatExpiry('2026-09-27T18:00:00Z', NOW)).toBe('in 6h');
      expect(formatExpiry('2026-09-30T12:00:00Z', NOW)).toBe('in 3d');
    });

    it('buckets expiry into a semantic severity', () => {
      expect(expirySeverity(undefined, NOW)).toBe('ok');
      expect(expirySeverity('2026-09-27T11:00:00Z', NOW)).toBe('critical');
      expect(expirySeverity('2026-09-27T12:30:00Z', NOW)).toBe('critical');
      expect(expirySeverity('2026-09-28T00:00:00Z', NOW)).toBe('warn');
      expect(expirySeverity('2026-09-30T12:00:00Z', NOW)).toBe('info');
      expect(expirySeverity('2027-01-01T00:00:00Z', NOW)).toBe('ok');
    });

    it('formats last-refresh as an "… ago" string, or Never', () => {
      expect(formatLastRefresh(undefined, NOW)).toBe('Never');
      expect(formatLastRefresh('2026-09-27T11:30:00Z', NOW)).toBe('30m ago');
      expect(formatLastRefresh('2026-09-27T06:00:00Z', NOW)).toBe('6h ago');
      expect(formatLastRefresh('2026-09-24T12:00:00Z', NOW)).toBe('3d ago');
    });
  });

  describe('per-executor grouping', () => {
    it('groups credentials by agent', () => {
      const grouped = groupCredentialsByAgent([
        view({ id: 'a', agent: 'claude' }),
        view({ id: 'b', agent: 'codex' }),
        view({ id: 'c', agent: 'claude' }),
      ]);
      expect(Object.keys(grouped).sort()).toEqual(['claude', 'codex']);
      expect(grouped['claude']!.map(c => c.id)).toEqual(['a', 'c']);
      expect(grouped['codex']!.map(c => c.id)).toEqual(['b']);
    });

    it('exposes one render row per executor lineage', () => {
      const model = toCredentialRenderModel(
        view({
          shared: false,
          executors: [
            {
              executor: 'laptop',
              urgency: 'none',
              health: 'healthy',
              reactive_unauthorized: false,
            },
            {
              executor: 'ci',
              urgency: 'expiry-re-login',
              health: 'recovering',
              reactive_unauthorized: false,
            },
          ],
        }),
      );
      expect(model.executors).toHaveLength(2);
      expect(model.executors.map(e => e.executor)).toEqual(['laptop', 'ci']);
    });

    it('carries the raw executor id beside the label, and none for a shared lineage', () => {
      // A caller passes the id back (a refresh); the label is translated, so a
      // caller comparing it to the English "Shared (fleet-wide)" breaks in
      // another locale (specs/Localization.md § Never-localized outputs).
      const model = toCredentialRenderModel(
        view({
          shared: true,
          executors: [
            { executor: null, urgency: 'none', health: 'healthy', reactive_unauthorized: false },
            {
              executor: 'laptop',
              urgency: 'none',
              health: 'healthy',
              reactive_unauthorized: false,
            },
          ],
        }),
      );
      expect(model.executors.map(e => e.executor)).toEqual(['Shared (fleet-wide)', 'laptop']);
      expect(model.executors.map(e => e.executorId)).toEqual([undefined, 'laptop']);
      expect('executorId' in model.executors[0]!).toBe(false);
    });
  });

  describe('recommendations', () => {
    it('recommends refresh for a reactively-invalidated credential', () => {
      const rec = recommendAction(
        view({
          executors: [
            {
              executor: null,
              urgency: 'reactive-invalidation',
              health: 'needs-attention',
              reactive_unauthorized: true,
            },
          ],
        }),
      );
      expect(rec.action).toBe('refresh');
    });

    it('recommends rotate for a rotation-due static key', () => {
      const rec = recommendAction(
        view({
          kind: 'static-key',
          executors: [
            {
              executor: null,
              urgency: 'rotation-due',
              health: 'healthy',
              reactive_unauthorized: false,
            },
          ],
        }),
      );
      expect(rec.action).toBe('rotate');
    });

    it('recommends no action for a healthy credential', () => {
      expect(recommendAction(view()).action).toBe('none');
    });

    it('surfaces a reset recommendation on a reactive fault', () => {
      const reactive = view({
        executors: [
          {
            executor: null,
            urgency: 'reactive-invalidation',
            health: 'needs-attention',
            reactive_unauthorized: true,
          },
        ],
      });
      expect(getResetRecommendation(reactive).recommended).toBe(true);
      expect(getResetRecommendation(view()).recommended).toBe(false);
    });
  });

  describe('NEVER-RENDER-SECRET invariant', () => {
    // A rogue/forward-compat wire object carrying secret-looking fields. The
    // viewmodel render path must expose NONE of these bytes.
    const SECRETS = {
      secret: 'SEALED-PLAINTEXT-MUST-NEVER-LEAK-abc123XYZ',
      access_token: 'oauth-access-token-do-not-leak-987',
      refresh_token: 'refresh-token-do-not-leak-654',
      cookie: 'session=deadbeefcookievalue',
      seed: 'JBSWY3DPEHPK3PXP',
      password: 'hunter2',
    };

    function pollutedView(): CredentialHealthView {
      return {
        ...view({
          executors: [
            {
              executor: null,
              urgency: 'reactive-invalidation',
              health: 'needs-attention',
              reactive_unauthorized: true,
              // Pollute the lineage too.
              ...(SECRETS as unknown as Record<string, never>),
            },
          ],
        }),
        ...(SECRETS as unknown as Record<string, never>),
      };
    }

    it('drops every secret field from the render model', () => {
      const model = toCredentialRenderModel(pollutedView());
      const serialized = JSON.stringify(model);
      for (const value of Object.values(SECRETS)) {
        expect(serialized).not.toContain(value);
      }
    });

    it('emits no key matching the secret-field pattern anywhere in the render model', () => {
      const model = toCredentialRenderModel(pollutedView());

      const offendingKeys: string[] = [];
      const walk = (node: unknown) => {
        if (Array.isArray(node)) {
          node.forEach(walk);
        } else if (node && typeof node === 'object') {
          for (const [key, child] of Object.entries(node)) {
            if (SECRET_FIELD_PATTERN.test(key)) {
              offendingKeys.push(key);
            }
            walk(child);
          }
        }
      };
      walk(model);
      expect(offendingKeys).toEqual([]);
    });
  });
});
