// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * X6 (JS) — the published conformance kit flags a breaking contract change
 * between two protocol versions while leaving an additive change unflagged, and
 * the host-mock / plugin-mock exchange conforms at frozen v1.
 */

import { describe, expect, it } from 'vitest';
import {
  CONTRACT_MAJOR,
  CONTRACT_MINOR,
  FROZEN_EXTENSION_POINTS,
  FROZEN_SERVICE_INTERFACES,
  MockHost,
  MockPlugin,
  checkCompatibility,
  loadGoldens,
  runConformance,
} from '../src/conformance.js';
import { schema } from '../src/protocol.js';

describe('X6 conformance harness', () => {
  it('frozen v1 constants are pinned', () => {
    expect(CONTRACT_MAJOR).toBe(1);
    // Minor 1: `slot/upsert` and the manifest's slot `location`.
    // Minor 2: the optional `span` placement hint and plugin options.
    // Minor 3: the `sessions.read` capability's `sessions/query` / `sessions/result`.
    // Minor 4: per-viewer status row content (`session` and `view` on
    // `contribution/open`, `viewer` on `contribution/close`).
    // Minor 5: the intents layer (`intent/run` / `intent/result`, the
    // `intent` slot action).
    // Minor 6: core providers (`service/invoke` to the core's `forge.provider`).
    // Minor 7: the `repositories.read` capability (`repositories/query` /
    // `repositories/result`, `repositories/register` / `register-result`).
    // Minor 8: its `branchPrefix`, `repositories/compare` /
    // `repositories/compare-result` and `repositories/changed` (RSF-M4).
    expect(CONTRACT_MINOR).toBe(8);
    expect(FROZEN_EXTENSION_POINTS).toEqual(['panel', 'inbox-item', 'activity-feed', 'slot']);
    expect(FROZEN_SERVICE_INTERFACES).toEqual([
      ['forge.provider', 1],
      ['ci.provider', 1],
    ]);
  });

  it('host mock accepts a conformant v1 plugin (the golden set)', () => {
    const report = runConformance(MockPlugin.conformantV1(), MockHost.atV1());
    expect(report.passed).toBe(true);
    expect(report.checked).toBeGreaterThan(0);
  });

  it('flags a breaking change but not an additive one', () => {
    const v1 = schema() as Record<string, any>;
    const goldens = loadGoldens();

    // Additive-only v2: a new OPTIONAL field + a brand-new definition.
    const v2Compatible = structuredClone(v1);
    v2Compatible['$defs']['PanelWebFrameParams']['properties']['priority'] = { type: 'number' };
    v2Compatible['$defs']['NewFutureParams'] = {
      type: 'object',
      required: ['x'],
      properties: { x: { type: 'string' } },
    };
    const compat = checkCompatibility(v1, goldens, v2Compatible);
    expect(compat.breaking).toBe(false);
    // The frozen goldens still pass a host mock speaking the additive v2.
    expect(runConformance(MockPlugin.conformantV1(), new MockHost(v2Compatible)).passed).toBe(true);

    // Breaking v2: promote an optional field to required.
    const v2Breaking = structuredClone(v1);
    v2Breaking['$defs']['PanelWebFrameParams']['properties']['checksum'] = { type: 'string' };
    v2Breaking['$defs']['PanelWebFrameParams']['required'] = ['contributionId', 'html', 'checksum'];
    const breaking = checkCompatibility(v1, goldens, v2Breaking);
    expect(breaking.breaking).toBe(true);
    expect(breaking.changes.some(c => c.kind === 'new-required-field')).toBe(true);
    expect(breaking.changes.some(c => c.kind === 'golden-rejected')).toBe(true);
    // The published host mock at the breaking v2 concretely rejects a v1 producer.
    expect(runConformance(MockPlugin.conformantV1(), new MockHost(v2Breaking)).passed).toBe(false);

    // A second breaking shape: retyping an existing field.
    const v2Retype = structuredClone(v1);
    v2Retype['$defs']['PanelWebFrameParams']['properties']['html'] = { type: 'number' };
    const retype = checkCompatibility(v1, goldens, v2Retype);
    expect(retype.breaking).toBe(true);
  });
});
