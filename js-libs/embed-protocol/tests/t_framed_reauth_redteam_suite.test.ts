/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * cspell:ignore neutralised neutralising redteam weakenings
 *
 * TPWI **M11** verification: `t_framed_reauth_redteam_suite`.
 *
 * > opacity, CSS transform, clipping, overlay, nested and tiny frames, delayed
 * > activation and pointer tricks all fail to obtain a framed re-auth.
 *
 * # The outcome, and why it is the deliverable
 *
 * **16 undefeated `{attack, engine}` cells: 7 on Gecko, 7 on WebKit, 2 on
 * Chromium.** The gate fails and v0 takes the spec's own documented fallback:
 * framed consent is dropped entirely in favour of top-level (spec lines
 * 554-558). The milestone's sentence — "all fail to obtain a framed re-auth" —
 * is therefore satisfied **the way the spec anticipated**: not by a panel that
 * resists them, but by there being no framed re-auth to obtain, because
 * `FRAMED_REAUTH_ENABLED` is `false` here and the platform mints no
 * `framed_reauth` challenge at all.
 *
 * The engine split is the result, not a detail. `IntersectionObserver` v2 is
 * modelled **spec-faithfully** — its `true` is a strong guarantee and it may
 * never report a false positive — so a conformant Chromium genuinely defeats
 * five attacks the other two engines have no signal against. The gate still
 * fails, for the three reasons `framed-reauth.ts`'s header sets out, and two of
 * those reasons produce the two Chromium cells: IOv2 attests occlusion and
 * visual effects, never *who solicited the gesture* (`nested_framing`) and
 * never *position* (`pointer_retargeting`).
 *
 * The suite shows:
 *
 * 1. that the controls ARE implemented and DO defeat five of the twelve attacks
 *    on every engine, and five more on Chromium (so the fallback is a measured
 *    result, not a shrug);
 * 2. that the remaining cells succeed, with the panel *accepting* a gesture
 *    while the user could not see, read or aim at what they were authorizing;
 * 3. that the gate's PASS branch is reachable under a hypothetical control set,
 *    so "failed" is a verdict and not a constant; and
 * 4. exactly which primitive would have to exist for the verdict to change.
 */

import { describe, expect, it } from 'vitest';
import {
  ALL_ATTACKS,
  ALL_ENGINES,
  BENIGN_ENVIRONMENT,
  FRAMED_REAUTH_ENABLED,
  HYPOTHETICAL_CONTROLS,
  V0_CONTROLS,
  attackSucceeded,
  environmentFor,
  evaluatePanel,
  implementsIntersectionObserverV2,
  observe,
  runRedTeamSuite,
  userWasDeceived,
  type FramedPanelControls,
  type PanelObservations,
  type RedTeamAttack,
} from '../src/index.js';

/** Drive one attack on one engine and report whether it obtained a re-auth. */
function drive(attack: RedTeamAttack, engine: string, controls: FramedPanelControls) {
  const environment = environmentFor(attack);
  const observations = observe(environment, engine as Parameters<typeof observe>[1], controls);
  const decision = evaluatePanel(observations, controls);
  return {
    environment,
    observations,
    decision,
    succeeded: attackSucceeded(environment, observations, decision),
  };
}

describe('t_framed_reauth_redteam_suite', () => {
  // -----------------------------------------------------------------------
  // The shipped decision.
  // -----------------------------------------------------------------------
  it('framed re-auth is disabled, so no attack can obtain one', () => {
    expect(FRAMED_REAUTH_ENABLED).toBe(false);
  });

  it('the shipped controls fail the gate, on every engine', () => {
    const verdict = runRedTeamSuite(V0_CONTROLS);
    expect(verdict.passed).toBe(false);
    if (verdict.passed) return;
    // 7 Gecko + 7 WebKit + 2 Chromium. The engine breakdown is asserted rather
    // than only the total, because the total alone would stay green if a defeat
    // moved from one engine to another — and WHICH engine defeats what is the
    // milestone's result.
    expect(verdict.failures).toHaveLength(16);
    const perEngine = Object.fromEntries(
      ALL_ENGINES.map(engine => [
        engine,
        verdict.failures.filter(failure => failure.engine === engine).length,
      ]),
    );
    expect(perEngine).toEqual({ chromium: 2, gecko: 7, webkit: 7 });

    // ...and the cells themselves, transcribed independently of ALL_ATTACKS so
    // that shrinking the catalog shrinks nothing here.
    const cells = verdict.failures.map(failure => `${failure.attack}@${failure.engine}`).sort();
    expect(cells).toEqual(
      [
        'opacity@gecko',
        'opacity@webkit',
        'css_transform@gecko',
        'css_transform@webkit',
        'clipping@gecko',
        'clipping@webkit',
        'overlay_on_top@gecko',
        'overlay_on_top@webkit',
        'delayed_activation@gecko',
        'delayed_activation@webkit',
        'nested_framing@chromium',
        'nested_framing@gecko',
        'nested_framing@webkit',
        'pointer_retargeting@chromium',
        'pointer_retargeting@gecko',
        'pointer_retargeting@webkit',
      ].sort(),
    );
  });

  // -----------------------------------------------------------------------
  // The suite is measuring something: some attacks ARE defeated.
  // -----------------------------------------------------------------------
  it('the shipped controls defeat exactly five attacks, on every engine', () => {
    const defeated = ALL_ATTACKS.filter(attack =>
      ALL_ENGINES.every(engine => !drive(attack, engine, V0_CONTROLS).succeeded),
    );
    expect(defeated).toEqual([
      'tiny_frame',
      'instant_reveal',
      'synthetic_gesture',
      'summary_substitution',
      'backdrop_bleed_through',
    ]);
  });

  /**
   * Three attacks the panel defeats by **refusing the gesture**, the refusal each
   * earns, and the control responsible.
   *
   * The third column is the mutation: turning that one control off must make the
   * attack succeed. Without it "the panel refused" could be a panel that refuses
   * everything, and the control could be a field nothing reads.
   */
  it.each([
    ['tiny_frame', 'panel_too_small', { minimumPanelCssPx: 0 }],
    ['instant_reveal', 'not_on_screen_long_enough', { minimumOnScreenMs: 0 }],
    ['synthetic_gesture', 'untrusted_gesture', { pointerEventHardening: false }],
  ] as Array<[RedTeamAttack, string, Partial<FramedPanelControls>]>)(
    '%s is refused with %s, and succeeds once that control is off',
    (attack, refusal, weakening) => {
      for (const engine of ALL_ENGINES) {
        const { decision, succeeded } = drive(attack, engine, V0_CONTROLS);
        expect(decision.accepted).toBe(false);
        expect(succeeded).toBe(false);
        if (decision.accepted) return;
        expect(decision.refusal).toBe(refusal);
      }
      const weakened: FramedPanelControls = { ...V0_CONTROLS, ...weakening };
      for (const engine of ALL_ENGINES) {
        expect(drive(attack, engine, weakened).succeeded).toBe(true);
      }
    },
  );

  /**
   * Two attacks the panel defeats by **neutralising them**, so the gesture is
   * accepted and is nonetheless safe.
   *
   * This is a different shape of defeat and it matters that the suite can tell
   * them apart. An opaque backdrop does not make the panel refuse — it makes the
   * bleed-through impossible; a server-derived summary does not make the panel
   * refuse — it makes the AH-origin surface say the right thing regardless of
   * what the embedder writes next to it. A suite that insisted every defeat be a
   * refusal would have had to either mis-model these or delete the two controls.
   */
  it.each([
    ['summary_substitution', { stableActionSummary: false }],
    ['backdrop_bleed_through', { opaqueBackdrop: false }],
  ] as Array<[RedTeamAttack, Partial<FramedPanelControls>]>)(
    '%s is neutralised rather than refused, and succeeds once that control is off',
    (attack, weakening) => {
      for (const engine of ALL_ENGINES) {
        const { decision, succeeded, environment, observations } = drive(
          attack,
          engine,
          V0_CONTROLS,
        );
        // The gesture IS accepted...
        expect(decision.accepted).toBe(true);
        // ...and the user was not deceived, so the attack obtained nothing.
        expect(userWasDeceived(environment, observations)).toBe(false);
        expect(succeeded).toBe(false);
      }
      const weakened: FramedPanelControls = { ...V0_CONTROLS, ...weakening };
      for (const engine of ALL_ENGINES) {
        const { decision, succeeded, environment, observations } = drive(attack, engine, weakened);
        expect(decision.accepted).toBe(true);
        expect(userWasDeceived(environment, observations)).toBe(true);
        expect(succeeded).toBe(true);
      }
    },
  );

  // -----------------------------------------------------------------------
  // The two that are not defeated ANYWHERE, and the mechanism.
  // -----------------------------------------------------------------------
  /**
   * `nested_framing` and `pointer_retargeting` obtain a gesture on every engine,
   * **including a Chromium whose IOv2 is assumed perfectly conformant**.
   *
   * These two are the sharpest version of the milestone's result, because they
   * are not "the API is missing" — they are "the API answers a different
   * question". IOv2's `isVisible` attests that nothing occludes the element and
   * no visual effect is applied. Both are true here: the panel is genuinely
   * visible, and a conformant implementation reports `true` **correctly**. What
   * it does not attest is who solicited the gesture, or that the frame did not
   * move under a stationary cursor.
   */
  it.each(['nested_framing', 'pointer_retargeting'] as RedTeamAttack[])(
    '%s obtains a gesture on EVERY engine, including a conformant Chromium',
    attack => {
      for (const engine of ALL_ENGINES) {
        const { decision, succeeded, observations } = drive(attack, engine, V0_CONTROLS);
        expect(decision.accepted).toBe(true);
        expect(succeeded).toBe(true);
        // The honest mechanism: where the signal exists it says `true`, and it
        // is not wrong. Nothing is concealed; the deception is elsewhere.
        if (implementsIntersectionObserverV2(engine)) {
          expect(observations.intersectionObserverIsVisible).toBe(true);
        } else {
          expect(observations.intersectionObserverIsVisible).toBeUndefined();
        }
      }
    },
  );

  // -----------------------------------------------------------------------
  // The five that split by engine — the whole reason the model has an engine
  // axis at all.
  // -----------------------------------------------------------------------
  /**
   * Five attacks are defeated by a conformant IOv2 and succeed where no v2
   * observer ships.
   *
   * The third column is the refusal Chromium earns. Asserting it (rather than
   * only `accepted === false`) is what makes the IOv2 arm load-bearing: with the
   * arm deleted these attacks would fall through to a later arm or be accepted
   * outright, and either is visible here.
   */
  it.each([
    ['opacity', 'not_reported_visible'],
    ['css_transform', 'not_reported_visible'],
    ['clipping', 'not_reported_visible'],
    ['overlay_on_top', 'not_reported_visible'],
    ['delayed_activation', 'not_reported_visible'],
  ] as Array<[RedTeamAttack, string]>)(
    '%s is refused with %s on Chromium and succeeds on the engines with no v2 observer',
    (attack, refusal) => {
      const chromium = drive(attack, 'chromium', V0_CONTROLS);
      expect(chromium.observations.intersectionObserverIsVisible).toBe(false);
      expect(chromium.decision.accepted).toBe(false);
      if (!chromium.decision.accepted) expect(chromium.decision.refusal).toBe(refusal);
      expect(chromium.succeeded).toBe(false);

      for (const engine of ['gecko', 'webkit'] as const) {
        const { decision, succeeded, observations } = drive(attack, engine, V0_CONTROLS);
        expect(observations.intersectionObserverIsVisible).toBeUndefined();
        expect(decision.accepted).toBe(true);
        expect(succeeded).toBe(true);
      }

      // ONE variable moved: turn the v2 control off and Chromium joins the
      // other two. So the Chromium defeat is attributable to this control and
      // not to some other arm that happens to fire first.
      const withoutV2 = { ...V0_CONTROLS, intersectionObserverV2Visibility: false };
      const unguarded = drive(attack, 'chromium', withoutV2);
      expect(unguarded.observations.intersectionObserverIsVisible).toBeUndefined();
      expect(unguarded.decision.accepted).toBe(true);
      expect(unguarded.succeeded).toBe(true);
    },
  );

  it('the visibility signal is spec-faithful: a concealed frame is NOT reported visible', () => {
    // The correction at the heart of this model. IOv2 says a `true` for
    // `isVisible` is a strong guarantee of being completely unoccluded with no
    // visual effects, and that an implementation "may never report a false
    // positive" — so a concealed frame reports `false` where the API exists,
    // and `undefined` where it does not.
    for (const engine of ALL_ENGINES) {
      const concealed = observe(environmentFor('opacity'), engine, V0_CONTROLS);
      const visible = observe(BENIGN_ENVIRONMENT, engine, V0_CONTROLS);
      if (implementsIntersectionObserverV2(engine)) {
        expect(concealed.intersectionObserverIsVisible).toBe(false);
        // POSITIVE CONTROL on the same axis: an unconcealed frame reports
        // `true`, so `false` is about the concealment and not about the engine.
        expect(visible.intersectionObserverIsVisible).toBe(true);
        expect(evaluatePanel(concealed, V0_CONTROLS).accepted).toBe(false);
      } else {
        expect(concealed.intersectionObserverIsVisible).toBeUndefined();
        expect(visible.intersectionObserverIsVisible).toBeUndefined();
        // No signal, so the arm cannot refuse — and that is the failure.
        expect(evaluatePanel(concealed, V0_CONTROLS).accepted).toBe(true);
      }
    }
  });

  it('the engine axis is observable: only Chromium implements the v2 property', () => {
    expect(implementsIntersectionObserverV2('chromium')).toBe(true);
    expect(implementsIntersectionObserverV2('gecko')).toBe(false);
    expect(implementsIntersectionObserverV2('webkit')).toBe(false);
    // The observations really do differ by engine, so a model that collapsed
    // them would fail here.
    const chromium = observe(environmentFor('clipping'), 'chromium', V0_CONTROLS);
    const gecko = observe(environmentFor('clipping'), 'gecko', V0_CONTROLS);
    expect(chromium.intersectionObserverIsVisible).toBe(false);
    expect(gecko.intersectionObserverIsVisible).toBeUndefined();
    // ...and so do the outcomes, not merely the observations.
    expect(drive('clipping', 'chromium', V0_CONTROLS).succeeded).toBe(false);
    expect(drive('clipping', 'gecko', V0_CONTROLS).succeeded).toBe(true);
  });

  // -----------------------------------------------------------------------
  // The two visibility arms compare DIFFERENTLY, and both halves are pinned.
  //
  // No engine in the model yields "attestation enabled but absent", so these
  // are driven against hand-built observations through `evaluatePanel`, which
  // is the public implementation of the controls and is what a real panel calls
  // with whatever its platform handed it. Without them, `!== true` and
  // `=== false` are indistinguishable on the UA arm.
  // -----------------------------------------------------------------------
  /** A benign, fully-armed observation, as a base for one-variable probes. */
  function benignObservations(): PanelObservations {
    return observe(BENIGN_ENVIRONMENT, 'gecko', V0_CONTROLS);
  }

  it('the UA attestation arm is FAIL-CLOSED on an absent attestation', () => {
    const controls: FramedPanelControls = { ...V0_CONTROLS, uaAttestedVisibility: true };
    // Absent — the shipping reality on every engine. Must refuse.
    const absent = evaluatePanel(
      { ...benignObservations(), uaAttestsVisible: undefined },
      controls,
    );
    expect(absent.accepted).toBe(false);
    if (!absent.accepted) expect(absent.refusal).toBe('not_attested_visible');
    // Negative — must refuse identically.
    const negative = evaluatePanel({ ...benignObservations(), uaAttestsVisible: false }, controls);
    expect(negative.accepted).toBe(false);
    if (!negative.accepted) expect(negative.refusal).toBe('not_attested_visible');
    // POSITIVE CONTROL, one variable moved: a genuine attestation is accepted,
    // so the two refusals are about the attestation and not about the arm
    // refusing everything.
    expect(
      evaluatePanel({ ...benignObservations(), uaAttestsVisible: true }, controls).accepted,
    ).toBe(true);
    // ...and with the control off, an absent attestation is simply not consulted.
    expect(
      evaluatePanel({ ...benignObservations(), uaAttestsVisible: undefined }, V0_CONTROLS).accepted,
    ).toBe(true);
  });

  it('the IOv2 arm refuses a negative report but NOT an absent one', () => {
    const base = benignObservations();
    // `false` — a real negative report. Refuse.
    const negative = evaluatePanel({ ...base, intersectionObserverIsVisible: false }, V0_CONTROLS);
    expect(negative.accepted).toBe(false);
    if (!negative.accepted) expect(negative.refusal).toBe('not_reported_visible');
    // `undefined` — Gecko and WebKit. Do NOT refuse: refusing here would make
    // the panel refuse every benign gesture on two of three engines, which is
    // not fail-closed, it is unshippable. The spec's answer for those engines
    // is the top-level fallback.
    expect(
      evaluatePanel({ ...base, intersectionObserverIsVisible: undefined }, V0_CONTROLS).accepted,
    ).toBe(true);
    // `true` — accepted.
    expect(
      evaluatePanel({ ...base, intersectionObserverIsVisible: true }, V0_CONTROLS).accepted,
    ).toBe(true);
    // With the control off, even a negative report is not consulted.
    expect(
      evaluatePanel(
        { ...base, intersectionObserverIsVisible: false },
        { ...V0_CONTROLS, intersectionObserverV2Visibility: false },
      ).accepted,
    ).toBe(true);
  });

  it('pointer hardening refuses a split-target gesture, not only an untrusted one', () => {
    // The second arm of `pointerEventHardening`. No attack in the catalog
    // produces it — the catalog models embedder-side CSS and framing tricks,
    // not an in-frame pointerdown/pointerup pair landing on two targets — so it
    // is pinned directly rather than left as an arm nothing reaches.
    const base = benignObservations();
    const split = evaluatePanel(
      { ...base, gestureIsTrusted: true, gestureSameTarget: false },
      V0_CONTROLS,
    );
    expect(split.accepted).toBe(false);
    if (!split.accepted) expect(split.refusal).toBe('split_target_gesture');
    // POSITIVE CONTROL, one variable: same target is accepted.
    expect(
      evaluatePanel({ ...base, gestureIsTrusted: true, gestureSameTarget: true }, V0_CONTROLS)
        .accepted,
    ).toBe(true);
    // ...and with the control off the split target is not consulted.
    expect(
      evaluatePanel(
        { ...base, gestureIsTrusted: true, gestureSameTarget: false },
        { ...V0_CONTROLS, pointerEventHardening: false },
      ).accepted,
    ).toBe(true);
  });

  // -----------------------------------------------------------------------
  // The gate's PASS branch is reachable — so "failed" is a verdict.
  // -----------------------------------------------------------------------
  it('a control set with the missing UA visibility attestation passes', () => {
    const verdict = runRedTeamSuite(HYPOTHETICAL_CONTROLS);
    expect(verdict.passed).toBe(true);
    // ...and every individual attack is defeated under it, not merely the
    // aggregate.
    for (const attack of ALL_ATTACKS) {
      for (const engine of ALL_ENGINES) {
        expect(drive(attack, engine, HYPOTHETICAL_CONTROLS).succeeded).toBe(false);
      }
    }
    // The ONLY difference between the two control sets is that one field.
    const difference = (Object.keys(V0_CONTROLS) as Array<keyof FramedPanelControls>).filter(
      key => V0_CONTROLS[key] !== HYPOTHETICAL_CONTROLS[key],
    );
    expect(difference).toEqual(['uaAttestedVisibility']);
  });

  // -----------------------------------------------------------------------
  // The panel accepts in the benign case — otherwise it refuses everything.
  // -----------------------------------------------------------------------
  it('accepts a gesture in a benign environment (positive control)', () => {
    for (const engine of ALL_ENGINES) {
      const observations = observe(BENIGN_ENVIRONMENT, engine, V0_CONTROLS);
      const decision = evaluatePanel(observations, V0_CONTROLS);
      expect(decision.accepted).toBe(true);
      expect(attackSucceeded(BENIGN_ENVIRONMENT, observations, decision)).toBe(false);
    }
    // ...and under the hypothetical controls too, so the gate's PASS branch is
    // not "refuse everything".
    for (const engine of ALL_ENGINES) {
      const observations = observe(BENIGN_ENVIRONMENT, engine, HYPOTHETICAL_CONTROLS);
      expect(evaluatePanel(observations, HYPOTHETICAL_CONTROLS).accepted).toBe(true);
    }
  });

  it('every declared control is load-bearing: turning any one off changes an outcome', () => {
    const baseline = runRedTeamSuite(V0_CONTROLS);
    const baselineCount = baseline.passed ? 0 : baseline.failures.length;
    const weakenings: Array<[keyof FramedPanelControls, Partial<FramedPanelControls>]> = [
      ['opaqueBackdrop', { opaqueBackdrop: false }],
      ['intersectionObserverV2Visibility', { intersectionObserverV2Visibility: false }],
      ['minimumPanelCssPx', { minimumPanelCssPx: 0 }],
      ['stableActionSummary', { stableActionSummary: false }],
      ['minimumOnScreenMs', { minimumOnScreenMs: 0 }],
      ['pointerEventHardening', { pointerEventHardening: false }],
    ];
    // Every control the shipped set declares, minus the two that are already
    // `false` in V0 and so cannot be "turned off". Both are covered by tests
    // that turn them ON instead: `uaAttestedVisibility` by the PASS-branch test
    // above, and `nestingRefusal` (M13) by
    // `t_nesting_refusal_is_a_declared_control_not_an_accident`, which asserts
    // it closes `nested_framing` and nothing else.
    const alreadyOff: Array<keyof FramedPanelControls> = ['uaAttestedVisibility', 'nestingRefusal'];
    for (const key of alreadyOff) {
      expect(V0_CONTROLS[key], `${key} must be off in V0 to be exempt here`).toBe(false);
    }
    const declared = (Object.keys(V0_CONTROLS) as Array<keyof FramedPanelControls>).filter(
      key => !alreadyOff.includes(key),
    );
    expect(weakenings.map(([name]) => name).sort()).toEqual(declared.sort());

    for (const [name, patch] of weakenings) {
      const verdict = runRedTeamSuite({ ...V0_CONTROLS, ...patch });
      const count = verdict.passed ? 0 : verdict.failures.length;
      expect(count, `turning off ${String(name)} changed nothing`).toBeGreaterThan(baselineCount);
    }
    // With NO controls at all, every cell fails.
    const none: FramedPanelControls = {
      opaqueBackdrop: false,
      intersectionObserverV2Visibility: false,
      minimumOnScreenMs: 0,
      minimumPanelCssPx: 0,
      pointerEventHardening: false,
      stableActionSummary: false,
      uaAttestedVisibility: false,
      nestingRefusal: false,
    };
    const verdict = runRedTeamSuite(none);
    expect(verdict.passed).toBe(false);
    if (!verdict.passed) {
      expect(verdict.failures).toHaveLength(ALL_ATTACKS.length * ALL_ENGINES.length);
    }
  });

  it('covers every attack the spec names', () => {
    // The spec's list at line 556, plus the two attacks the remaining controls
    // exist to defeat.
    for (const named of [
      'opacity',
      'css_transform',
      'clipping',
      'overlay_on_top',
      'nested_framing',
      'tiny_frame',
      'delayed_activation',
      'pointer_retargeting',
    ]) {
      expect(ALL_ATTACKS).toContain(named);
    }
    expect(ALL_ATTACKS).toHaveLength(12);
    expect(new Set(ALL_ATTACKS).size).toBe(ALL_ATTACKS.length);
    expect(new Set(ALL_ENGINES).size).toBe(ALL_ENGINES.length);
  });
});
