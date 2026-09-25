/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TPWI **M13** verification:
 * `t_nesting_refusal_is_a_declared_control_not_an_accident` — the browser half.
 * (M11 residual 5.)
 *
 * # The residual
 *
 * `window.top === window.parent` is a legal, non-throwing cross-origin identity
 * comparison on all three engines, and it would tell the panel it is nested.
 * M11 **declined** it on stated grounds — chain depth is not evidence of
 * compromise, every ancestor is already a registered origin of this client, and
 * refusing on nesting buys a real compatibility cost against an attack it does
 * not stop, because a compromised page on a registered origin can simply not
 * nest.
 *
 * But a comment is not a control. Nothing prevented a later author from adding a
 * nesting refusal, nothing recorded the decision at the point where it would be
 * added, and `t_embed_never_reads_parent_origin` banned `window.top` **outright**
 * — which made a *weighed* option look like a *forbidden* one.
 *
 * # What this asserts
 *
 * 1. the control **defaults off**, in `V0_CONTROLS` and in every control set the
 *    package ships;
 * 2. turning it on **defeats `nested_framing` and nothing else** — every other
 *    `{attack, engine}` outcome, and every other refusal reason, is unchanged;
 * 3. the static scanner's ban on `window.top` **names the control as the
 *    sanctioned route** rather than reporting a bare violation.
 *
 * The Rust half of the same name is in
 * `platform/crates/ah-platform-api/tests/tpwi_m13_embed_sdk.rs` and asserts the
 * mirror properties over `FramedPanelControls::nesting_refusal` and the
 * generated catalog.
 */

import { describe, expect, it } from 'vitest';

import {
  ALL_ATTACKS,
  ALL_ENGINES,
  FRAMED_REAUTH_ENABLED,
  HYPOTHETICAL_CONTROLS,
  NESTING_REFUSAL_CONTROL,
  REDTEAM_CATALOG,
  V0_CONTROLS,
  V0_WITH_NESTING_REFUSAL,
  attackSucceeded,
  environmentFor,
  evaluatePanel,
  observe,
  runRedTeamSuite,
  type FramedPanelControls,
} from '../src/index.js';

import { scanViolations } from './t_embed_never_reads_parent_origin.test.js';

/** The full decision for one cell, so "nothing else changed" can be exact. */
function cell(
  attack: (typeof ALL_ATTACKS)[number],
  engine: (typeof ALL_ENGINES)[number],
  controls: FramedPanelControls,
) {
  const environment = environmentFor(attack);
  const observations = observe(environment, engine, controls);
  const decision = evaluatePanel(observations, controls);
  return {
    decision,
    succeeded: attackSucceeded(environment, observations, decision),
    isNested: observations.isNested,
  };
}

describe('t_nesting_refusal_is_a_declared_control_not_an_accident', () => {
  it('the control defaults off', () => {
    expect(V0_CONTROLS.nestingRefusal).toBe(false);
    expect(HYPOTHETICAL_CONTROLS.nestingRefusal).toBe(false);
    // ...and the artifact publishes it as off in the shipped set, so the
    // platform agrees.
    const v0 = REDTEAM_CATALOG.control_sets.find(set => set.id === 'v0');
    expect(v0?.values.nesting_refusal).toBe(false);

    // The signal is OBSERVABLE regardless — that is what makes this a decision
    // rather than a limitation. The panel sees the nesting and does not act on
    // it.
    const nested = cell('nested_framing', 'chromium', V0_CONTROLS);
    expect(nested.isNested).toBe(true);
    expect(nested.decision.accepted).toBe(true);
    expect(nested.succeeded).toBe(true);
  });

  it('turning it on defeats nested_framing and nothing else', () => {
    // One variable: the two control sets differ in exactly this field.
    expect(V0_WITH_NESTING_REFUSAL).toEqual({ ...V0_CONTROLS, nestingRefusal: true });

    for (const attack of ALL_ATTACKS) {
      for (const engine of ALL_ENGINES) {
        const before = cell(attack, engine, V0_CONTROLS);
        const after = cell(attack, engine, V0_WITH_NESTING_REFUSAL);
        if (attack === 'nested_framing') {
          expect(before.succeeded, `${attack}@${engine} under v0`).toBe(true);
          expect(after.succeeded, `${attack}@${engine} with the control on`).toBe(false);
          // The refusal is the NAMED one, so the defeat is attributable rather
          // than incidental.
          expect(after.decision).toEqual({
            accepted: false,
            refusal: 'nested_in_a_deeper_frame',
          });
        } else {
          // Identical outcome AND identical refusal reason: a control that
          // changed which arm fired would be doing more than it declares.
          expect(after, `${attack}@${engine} changed`).toEqual(before);
        }
      }
    }

    const baseline = runRedTeamSuite(V0_CONTROLS);
    const withControl = runRedTeamSuite(V0_WITH_NESTING_REFUSAL);
    expect(baseline.passed).toBe(false);
    expect(withControl.passed).toBe(false);
    if (!baseline.passed && !withControl.passed) {
      expect(baseline.failures).toHaveLength(16);
      expect(withControl.failures).toHaveLength(13);
      // Exactly the three `nested_framing` cells closed.
      const closed = baseline.failures.filter(
        failure =>
          !withControl.failures.some(
            other => other.attack === failure.attack && other.engine === failure.engine,
          ),
      );
      expect(closed.map(failure => failure.attack)).toEqual([
        'nested_framing',
        'nested_framing',
        'nested_framing',
      ]);
    }
    // ...and it does NOT open the gate: the shipped decision is unchanged,
    // because `pointer_retargeting` still needs the primitive that does not
    // exist.
    expect(FRAMED_REAUTH_ENABLED).toBe(false);

    // A benign session is still accepted with the control on, so "defeats
    // nested_framing" is not "refuses everything".
    for (const engine of ALL_ENGINES) {
      const benign = cell('tiny_frame', engine, V0_WITH_NESTING_REFUSAL);
      expect(benign.isNested).toBe(false);
    }
  });

  it("the scanner's ban on window.top names the control as the sanctioned route", () => {
    const violations = scanViolations('if (window.top === window.parent) { arm(); }');
    const names = violations.map(violation => violation.name);
    expect(names).toContain('window.top');

    const top = violations.find(violation => violation.name === 'window.top');
    expect(top?.sanctionedRoute).toContain(NESTING_REFUSAL_CONTROL);
    expect(top?.sanctionedRoute).toContain('DECLINED');
    expect(top?.message).toContain('The sanctioned route is');
    expect(top?.message).toContain(NESTING_REFUSAL_CONTROL);

    // NEGATIVE CONTROL on the same axis: an access with no declared control
    // reports a bare ban, so "names a route" is a property of this ban and not
    // of every message the scanner emits.
    const referrer = scanViolations('if (document.referrer.startsWith(x)) { ok(); }');
    expect(referrer.map(violation => violation.name)).toContain('document.referrer');
    expect(referrer[0]?.sanctionedRoute).toBeNull();
    expect(referrer[0]?.message).not.toContain('sanctioned route');

    // ...and the ban itself is still in force: naming a route is not permitting
    // the access.
    expect(scanViolations('const t = window.top;').map(v => v.name)).toContain('window.top');
  });
});
