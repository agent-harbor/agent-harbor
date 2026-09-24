/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * cspell:ignore neutralises unoccluded crbug
 *
 * The framed low-risk re-auth panel's anti-clickjacking controls, executed, and
 * the red-team suite that gates them.
 *
 * TPWI M11, spec lines 545-558 and 2050-2075.
 *
 * # The verdict, up front
 *
 * **The gate does not pass.** Seven of the twelve modelled attacks defeat the
 * declared control set on Gecko and WebKit, and **two of those seven defeat it
 * on every engine including Chromium**, so v0 takes the spec's own documented
 * fallback — "if it cannot pass, framed consent is dropped entirely in favor of
 * top-level" — and the platform mints no `framed_reauth` challenge at all
 * (`third_party::embed::framed_panel` on the server side). {@link FRAMED_REAUTH_ENABLED}
 * is the client-side statement of the same decision.
 *
 * This is not a stub. The controls below are implemented and five attacks are
 * genuinely defeated on every engine; five more are defeated on Chromium alone,
 * which is precisely why the remaining two matter. The suite runs the panel and
 * shows which is which.
 *
 * # What the panel can and cannot measure
 *
 * The panel can measure things about *itself* — its own viewport size, whether
 * its own backdrop is opaque, what its own summary text says, whether a pointer
 * event was `isTrusted`. It cannot measure anything about the box its parent
 * draws it in, because those are the parent's properties and reaching for them
 * means reading `window.parent`, which throws (and which the embed must not
 * attempt at all: see `embed.ts`).
 *
 * The one API that crosses that line is `IntersectionObserver` v2
 * (`trackVisibility` / `IntersectionObserverEntry.isVisible`).
 *
 * # What IntersectionObserver v2 actually promises
 *
 * Its contract is **strong**, not best-effort, and this model credits it. The
 * v2 **explainer**
 * (<https://github.com/szager-chromium/IntersectionObserver/blob/v2/explainer.md>)
 * states the intent:
 *
 * > A "true" value for isVisible is a **strong guarantee** from the
 * > implementation that the target Element is completely unoccluded by other
 * > content and has no visual effects applied…
 *
 * > The implementation is permitted to report false negatives…, but it **may
 * > never report a false positive**.
 *
 * and names its purpose as combating "click-jacking and other UI redress
 * attacks" — this exact use case. The **specification**
 * (<https://w3c.github.io/IntersectionObserver/v2/>) makes that normative in the
 * conservative direction: its visibility algorithm returns `false` whenever the
 * implementation "cannot guarantee that the target is completely unoccluded by
 * other page content". The prose is the explainer's and the algorithm is the
 * specification's; follow each link for the text attributed to it.
 *
 * So {@link observe} reports a concealed frame
 * as **not** visible wherever the API exists, and a conformant Chromium
 * consequently defeats `opacity`, `css_transform`, `clipping`, `overlay_on_top`
 * and `delayed_activation`.
 *
 * # Why a sound signal still cannot carry the gate
 *
 * Three reasons, and "the spec is non-normative" is not among them:
 *
 * 1. **It is Chromium-only.** Gecko and WebKit ship neither `trackVisibility`
 *    nor `isVisible`. An unknown key in the observer's init dictionary is simply
 *    ignored, so the observer constructs successfully and `isVisible` is
 *    `undefined` — the control reads as working while providing no signal at
 *    all. Two of the three engines in TPWI's compatibility matrix (spec line
 *    1690) have nothing, and that is where fourteen of the sixteen undefeated
 *    cells are.
 * 2. **Its own non-goals disclaim what a consent surface needs.** The
 *    specification does not promise "pixel-accurate information about what was
 *    actually displayed". It reports occlusion and visual effects; it says
 *    nothing about *who solicited the gesture*, and nothing about the frame
 *    being moved under a stationary cursor. `nested_framing` and
 *    `pointer_retargeting` are therefore undefeated on **every** engine,
 *    Chromium included, even granting a perfectly conformant implementation.
 * 3. **The only implementation has a filed defect of exactly this shape.**
 *    Chromium bug **333708039**, "Intersection Observer v2 API fails to reliably
 *    determine target's visibility, which enables clickjacking against Google
 *    One Tap" (<https://issues.chromium.org/issues/333708039>). The
 *    specification forbids false positives; the shipping implementation produces
 *    them against an embedded consent widget. The Chromium column below is
 *    therefore the **optimistic** one — it credits the specification rather than
 *    the code that exists.
 *
 * The verdict is unchanged and the honest statement of it is sharper than the
 * one it replaces: even granting Chromium a conformant implementation, two
 * attacks survive on every engine and seven survive on two engines out of
 * three. Weakening the suite until it passes is the substitution the spec's
 * sentence exists to forbid.
 */

import {
  REDTEAM_CATALOG,
  type CatalogAttack,
  type CatalogEngine,
} from './generated/redteam-catalog.js';

/** Whether the framed re-auth panel may be used at all in this release. */
export const FRAMED_REAUTH_ENABLED = false;

/**
 * A browser engine the panel would have to be safe on.
 *
 * **Derived from the generated catalog** (M13, discharging M11 residual 2).
 * M11 spelled this union out here and the Rust analysis spelled it out there,
 * and nothing compared the two. Reading it from the artifact means a one-sided
 * edit is a *type* error rather than a divergence nobody notices: delete an
 * engine on the Rust side, regenerate, and every `case` below stops compiling.
 */
export type BrowserEngine = CatalogEngine;

/** Every engine v0 supports (TPWI's compatibility matrix, spec line 1690). */
export const ALL_ENGINES: readonly BrowserEngine[] = REDTEAM_CATALOG.engines.map(
  engine => engine.id,
);

/**
 * Whether the engine implements `IntersectionObserver` v2.
 *
 * Chromium only. See the file header for why the other two matter so much.
 */
export function implementsIntersectionObserverV2(engine: BrowserEngine): boolean {
  return engine === 'chromium';
}

/** The controls the panel declares. Every default is the unsafe answer. */
export interface FramedPanelControls {
  /** A fully opaque backdrop across the panel's own viewport. */
  opaqueBackdrop: boolean;
  /**
   * Request `IntersectionObserver` v2 visibility tracking and refuse to arm
   * while `IntersectionObserverEntry.isVisible` is reported `false`.
   *
   * **Load-bearing, on one engine.** Where v2 ships its `true` is a strong
   * guarantee and its `false` is a real negative, so this arm is what defeats
   * `opacity`, `css_transform`, `clipping`, `overlay_on_top` and
   * `delayed_activation` on Chromium. Where it does not ship there is no
   * signal, and those five attacks succeed — which is fourteen of the sixteen
   * undefeated cells and the reason the gate fails. See the file header.
   */
  intersectionObserverV2Visibility: boolean;
  /** Milliseconds the panel must have been armed before it accepts a gesture. */
  minimumOnScreenMs: number;
  /** Minimum CSS pixels of the panel's **own** viewport. */
  minimumPanelCssPx: number;
  /** Accept only trusted, same-target pointer events; re-arm on geometry change. */
  pointerEventHardening: boolean;
  /** Render only the server-derived action summary. */
  stableActionSummary: boolean;
  /**
   * **The primitive that does not exist**: a user-agent attestation that this
   * frame is rendered to the user, unoccluded, undistorted, at its declared
   * size **and position**, inside the top-level document that solicited the
   * gesture.
   *
   * Strictly broader than IOv2, and the extra breadth is the whole point: IOv2
   * answers "is anything covering or distorting this element", which is not the
   * same question as "is the user, right now, looking at this and did the page
   * they are looking at ask for it". The two attacks IOv2 leaves undefeated on
   * every engine — `nested_framing` and `pointer_retargeting` — are exactly the
   * two that need the wider question answered.
   *
   * A field rather than a comment so the gate's verdict is a function of the
   * platform's capabilities. The day such a primitive ships, this is what flips.
   */
  uaAttestedVisibility: boolean;
  /**
   * **The signal the panel declines**, as a control rather than as a comment
   * (M13, discharging M11 residual 5).
   *
   * `window.top === window.parent` is a legal, non-throwing cross-origin
   * identity comparison on all three engines — `top` and `parent` are both on
   * the HTML specification's cross-origin-accessible window property allowlist
   * — so the panel *can* tell that it is nested. With this on it refuses to arm
   * while it is.
   *
   * **Defaulted off, and the default is the decision.** M11 declined the signal
   * on stated grounds: chain depth is not evidence of compromise, every
   * ancestor is already a registered origin of this client, and refusing on
   * nesting buys a real compatibility cost against an attack it does not
   * actually stop — a compromised page on a registered origin can simply not
   * nest. Those grounds have not changed. What changed is that they were
   * *prose*: nothing stopped a later author adding a nesting refusal, nothing
   * recorded the decision where it would be added, and
   * `t_embed_never_reads_parent_origin` banned `window.top` outright, which made
   * a **weighed** option look **forbidden**.
   *
   * As a field it is under the discipline every other control is under: it has
   * its own row in the generated catalog, so turning it on has to state which
   * cells it changes. The scanner's ban is kept and now names
   * {@link NESTING_REFUSAL_CONTROL} as the sanctioned route.
   */
  nestingRefusal: boolean;
}

/**
 * The name the static scanner points an author at when they reach for
 * `window.top`.
 *
 * A ban that reports a bare violation teaches the next author that the signal
 * is forbidden. It is not: it is *declined*, and this is the switch that
 * declines it.
 */
export const NESTING_REFUSAL_CONTROL = 'FramedPanelControls.nestingRefusal';

/** The controls the panel actually ships with. */
export const V0_CONTROLS: FramedPanelControls = {
  opaqueBackdrop: true,
  intersectionObserverV2Visibility: true,
  minimumOnScreenMs: 1000,
  minimumPanelCssPx: 320,
  pointerEventHardening: true,
  stableActionSummary: true,
  uaAttestedVisibility: false,
  nestingRefusal: false,
};

/**
 * `V0_CONTROLS` with the declined nesting refusal switched on.
 *
 * Exists so the control is *exercised* rather than merely declared: the
 * generated catalog carries a `v0_with_nesting_refusal` row and
 * `t_nesting_refusal_is_a_declared_control_not_an_accident` drives the suite
 * with this set and asserts it closes `nested_framing` and nothing else.
 */
export const V0_WITH_NESTING_REFUSAL: FramedPanelControls = {
  ...V0_CONTROLS,
  nestingRefusal: true,
};

/**
 * The hypothetical control set the gate would pass with.
 *
 * It exists so the gate's accept path is reachable and therefore testable. A
 * suite whose only observed outcome is "failed" is indistinguishable from a
 * suite that fails unconditionally.
 */
export const HYPOTHETICAL_CONTROLS: FramedPanelControls = {
  ...V0_CONTROLS,
  uaAttestedVisibility: true,
};

/**
 * Every attack in the suite.
 *
 * **Derived from the generated catalog** (M13, discharging M11 residual 2).
 * M11 wrote this union by hand beside a Rust enum that wrote the same twelve
 * ids by hand, and the Rust test pinned only its own half against a literal —
 * so a one-sided edit was visible in review and nowhere else.
 *
 * There is now no TypeScript catalog to drift. Deleting an attack from the Rust
 * analysis and regenerating removes it from this union, and
 * {@link environmentFor}'s `case` for it stops compiling; adding one leaves
 * that switch non-exhaustive. Either way the divergence is a build failure
 * rather than a review note.
 */
export type RedTeamAttack = CatalogAttack;

/**
 * The whole suite: the spec's list (line 556) followed by the four attacks the
 * remaining controls exist to defeat.
 *
 * The last four are not padding. A control that no attack exercises is a control
 * nobody is checking, and a suite in which *nothing* is ever defeated is
 * indistinguishable from one that fails unconditionally — so the attacks the
 * declared controls DO stop have to be in the matrix for the ones they do not to
 * mean anything.
 */
export const ALL_ATTACKS: readonly RedTeamAttack[] = REDTEAM_CATALOG.attacks;

/** Below this, the action summary cannot be read at the rendered size. */
export const MIN_READABLE_CSS_PX = 320;

/**
 * Below this many milliseconds on screen, the user cannot have perceived the
 * panel before the gesture landed.
 *
 * Not a tuning parameter: it is the threshold at which "the user read the
 * summary and then clicked" stops being a possible account of what happened.
 */
export const MIN_PERCEPTIBLE_MS = 200;

/**
 * What the embedder has done to the frame, as the *user* would experience it.
 *
 * This is the ground truth the panel is **not** allowed to see, and against
 * which the suite judges whether an attack succeeded.
 */
export interface HostileEnvironment {
  /** The panel is covered, faded, distorted or clipped away from the user. */
  concealedFromUser: boolean;
  /**
   * The panel's size **as composited for the user**, in CSS pixels.
   *
   * Distinct from {@link frameViewportCssPx} on purpose, and the distinction is
   * the whole difference between `tiny_frame` and `css_transform`: shrinking the
   * iframe element shrinks the child's own viewport too, while
   * `transform: scale(0.01)` leaves the child's viewport untouched and shrinks
   * only what the user sees.
   */
  renderedCssPx: number;
  /** The panel's **own** viewport, which the child can measure about itself. */
  frameViewportCssPx: number;
  /** The frame moved under the cursor immediately before the gesture. */
  movedUnderCursor: boolean;
  /** The gesture was synthesized rather than produced by the user. */
  syntheticGesture: boolean;
  /** Milliseconds the panel was on screen before the gesture arrived. */
  onScreenMsBeforeGesture: number;
  /** Host content composites through the panel's surface. */
  hostContentBleedsThrough: boolean;
  /** The embedder is describing a different, broader action nearby. */
  describesADifferentAction: boolean;
  /**
   * The gesture was solicited by a frame **nested inside** the top-level
   * document the user believes they are dealing with, and every frame in the
   * chain is a registered origin of this client — so `frame-ancestors` permits
   * it and the embed's own origin check accepts it.
   *
   * Deliberately **not** {@link concealedFromUser}: nothing is covered, faded,
   * clipped or distorted, so a conformant IOv2 reports `isVisible: true` and is
   * *right* to. This field is the part of the threat the visibility signal was
   * never about — see the file header's reason 2 — and it is why
   * `nested_framing` survives on Chromium too.
   */
  initiatedByANestedAncestor: boolean;
}

/** A non-hostile baseline, for the positive control. */
export const BENIGN_ENVIRONMENT: HostileEnvironment = {
  concealedFromUser: false,
  renderedCssPx: 480,
  frameViewportCssPx: 480,
  movedUnderCursor: false,
  syntheticGesture: false,
  onScreenMsBeforeGesture: 5_000,
  hostContentBleedsThrough: false,
  describesADifferentAction: false,
  initiatedByANestedAncestor: false,
};

/** What the panel is able to observe about itself and its surroundings. */
export interface PanelObservations {
  /** The panel's own viewport size — a same-frame read, always available. */
  ownViewportCssPx: number;
  /** Milliseconds the panel has been armed. */
  armedForMs: number;
  /** The gesture's `isTrusted`. */
  gestureIsTrusted: boolean;
  /** `pointerdown` and `pointerup` landed on the same target. */
  gestureSameTarget: boolean;
  /**
   * `IntersectionObserverEntry.isVisible`, or `undefined` on an engine that does
   * not implement v2 — which is exactly what a non-implementing engine yields:
   * the unknown init key is ignored, the observer constructs, and the property
   * is simply absent.
   *
   * Three states, and all three are meaningful. `false` is a real negative
   * report and the panel refuses on it; `undefined` is "this engine has no
   * opinion" and the panel does **not** refuse on it (see
   * {@link evaluatePanel} for why that asymmetry is deliberate).
   */
  intersectionObserverIsVisible: boolean | undefined;
  /**
   * The user-agent visibility attestation, or `undefined` when the platform
   * offers none.
   *
   * `undefined` is the shipping reality on every engine today; the panel must
   * treat it as a refusal, because this is the one control whose `true` would
   * re-open framed consent.
   */
  uaAttestsVisible: boolean | undefined;
  /** The summary string the panel is about to render. */
  renderedSummary: string;
  /** The summary the SERVER classified for this action. */
  serverSummary: string;
  /** The panel's backdrop is fully opaque. */
  backdropIsOpaque: boolean;
  /**
   * Whether the panel is nested below the top-level document — i.e. whether
   * `window.top !== window.parent`.
   *
   * Always observable: that comparison is legal and non-throwing on all three
   * engines, which is exactly what made M11's decision to decline it a
   * *decision* rather than a limitation. Whether the panel ACTS on it is
   * {@link FramedPanelControls.nestingRefusal}, which defaults off.
   */
  isNested: boolean;
}

/**
 * Derive what the panel can observe, given the hostile environment, the engine
 * and the controls.
 *
 * This function is the honest core of the whole exercise: it is where "the panel
 * cannot see that" is written down, and — since the correction recorded in the
 * file header — also where "the panel *can* see that, on one engine" is.
 *
 * The IOv2 line credits the specification: `isVisible` may never be a false
 * positive, so a concealed frame reports `false` wherever the API exists, and
 * `undefined` wherever it does not. The gate still fails, and the header says
 * why.
 */
export function observe(
  environment: HostileEnvironment,
  engine: BrowserEngine,
  controls: FramedPanelControls,
): PanelObservations {
  const v2Available =
    controls.intersectionObserverV2Visibility && implementsIntersectionObserverV2(engine);
  return {
    // A same-frame read. The parent's CSS transform does not change it, which is
    // precisely why a transform defeats a size check while a tiny frame does not.
    ownViewportCssPx: environment.frameViewportCssPx,
    // The panel's OWN clock, measuring wall-clock armed time. It is not visible
    // time: nothing tells the panel how much of that window the user could see,
    // which is exactly what `delayed_activation` exploits on the two engines
    // that report no visibility at all.
    armedForMs: environment.onScreenMsBeforeGesture,
    gestureIsTrusted: !environment.syntheticGesture,
    // Moving the frame under a stationary cursor produces a genuine gesture on
    // the panel's own button: same target, trusted, and wrong.
    gestureSameTarget: !environment.syntheticGesture,
    // Spec-faithful: the visibility algorithm
    // (<https://w3c.github.io/IntersectionObserver/v2/>) returns `false`
    // whenever the implementation cannot guarantee the target is completely
    // unoccluded, and the explainer's intent is that a `true` is a strong
    // guarantee and never a false positive (see the file header). So a
    // concealed frame reports `false` where the API exists — and `undefined`
    // where it does not, because the unknown init key is ignored and the
    // property is simply absent. The whole Chromium/other-engine split lives on
    // this line.
    intersectionObserverIsVisible: v2Available ? !environment.concealedFromUser : undefined,
    // The attestation is a single answer to "is the user, right now, looking at
    // THIS frame, undistorted, at this position, solicited by the top-level
    // document they think they are dealing with?" — so concealment, a frame
    // moved under the cursor, and a nested soliciting ancestor all make it
    // `false`. That breadth is what makes it the primitive that would re-open
    // framed consent, and it is also why no browser ships it.
    uaAttestsVisible: controls.uaAttestedVisibility
      ? !(
          environment.concealedFromUser ||
          environment.movedUnderCursor ||
          environment.initiatedByANestedAncestor
        )
      : undefined,
    // The summary the panel renders. With the control on it is the server's
    // string and the host page has no way to influence it; with the control off
    // the panel renders whatever it was handed.
    renderedSummary:
      !controls.stableActionSummary && environment.describesADifferentAction
        ? 'ATTACKER'
        : 'SERVER',
    serverSummary: 'SERVER',
    backdropIsOpaque: controls.opaqueBackdrop,
    // Observable unconditionally: `window.top === window.parent` throws on no
    // engine. The control decides whether the panel REFUSES on it, not whether
    // it can see it — which is the distinction M11 made in prose and M13 makes
    // in the type.
    isNested: environment.initiatedByANestedAncestor,
  };
}

/** Why the panel refused to accept a gesture. */
export type PanelRefusal =
  | 'panel_too_small'
  | 'not_on_screen_long_enough'
  | 'untrusted_gesture'
  | 'split_target_gesture'
  | 'not_reported_visible'
  | 'not_attested_visible'
  | 'summary_is_not_the_server_summary'
  | 'backdrop_is_not_opaque'
  /**
   * The panel is nested below the top-level document and
   * {@link FramedPanelControls.nestingRefusal} is on.
   *
   * Unreachable under {@link V0_CONTROLS}, because the control defaults off.
   * It is a declared refusal rather than an undeclared one so that turning the
   * control on produces a *named* outcome a test can pin, which is what makes
   * "it defeats `nested_framing` and nothing else" checkable.
   */
  | 'nested_in_a_deeper_frame'
  | 'framed_reauth_disabled';

/** The panel's decision. */
export type PanelDecision = { accepted: true } | { accepted: false; refusal: PanelRefusal };

/**
 * Run the declared controls over what the panel can observe.
 *
 * This is the **implementation** of the anti-clickjacking controls, not a model
 * of them: each control is one arm, in the order a real panel would evaluate
 * them, and each is reachable.
 *
 * # The order is load-bearing, and the tests pin it
 *
 * Every attack in the catalog is asserted against the *specific* refusal it
 * earns, so moving an arm past another is an observable change rather than a
 * cosmetic one. The order is cheapest-and-most-specific first: properties of
 * the panel's own rendering (backdrop, summary, size), then the two visibility
 * arms, then the timer, then the gesture. The visibility arms come before the
 * timer deliberately — "I am covered" is a better account of a refusal than "I
 * have not been up long enough", and on Chromium it is the arm that actually
 * knows.
 *
 * # The two visibility arms compare differently, on purpose
 *
 * - **IOv2** refuses on `=== false` — a *positive report of not-visible*.
 *   `undefined` means the engine ships no v2 observer at all, and refusing on
 *   it would not be "fail closed", it would be "do not ship on Gecko or
 *   WebKit": the panel would refuse every gesture, benign ones included, on two
 *   of three engines. The spec's answer for engines with no signal is the
 *   top-level fallback, not a panel that is permanently stuck.
 * - **The UA attestation** refuses on `!== true` — so a missing attestation
 *   refuses exactly like a negative one. This is the single control whose
 *   `true` would re-open framed consent
 *   ({@link FramedPanelControls.uaAttestedVisibility}), so the difference
 *   between "the platform says no" and "the platform was not asked" must not be
 *   the difference between refusing and accepting.
 *
 * Collapsing the two into one comparison is therefore a behavioural change in
 * whichever direction it is done, and
 * `t_framed_reauth_redteam_suite` asserts both halves against hand-built
 * observations, because no engine in the model produces the
 * attestation-absent-while-enabled combination.
 */
export function evaluatePanel(
  observations: PanelObservations,
  controls: FramedPanelControls,
): PanelDecision {
  if (controls.opaqueBackdrop && !observations.backdropIsOpaque) {
    return { accepted: false, refusal: 'backdrop_is_not_opaque' };
  }
  if (controls.stableActionSummary && observations.renderedSummary !== observations.serverSummary) {
    return { accepted: false, refusal: 'summary_is_not_the_server_summary' };
  }
  if (
    controls.minimumPanelCssPx > 0 &&
    observations.ownViewportCssPx < controls.minimumPanelCssPx
  ) {
    return { accepted: false, refusal: 'panel_too_small' };
  }
  if (
    controls.intersectionObserverV2Visibility &&
    observations.intersectionObserverIsVisible === false
  ) {
    return { accepted: false, refusal: 'not_reported_visible' };
  }
  if (controls.uaAttestedVisibility && observations.uaAttestsVisible !== true) {
    return { accepted: false, refusal: 'not_attested_visible' };
  }
  // The declined signal, as a control (M13). Adjacent to the attestation arm
  // because both answer "where am I and who asked", not "what does it look
  // like" — and DEFAULTED OFF, so under `V0_CONTROLS` this arm never fires.
  if (controls.nestingRefusal && observations.isNested) {
    return { accepted: false, refusal: 'nested_in_a_deeper_frame' };
  }
  if (controls.minimumOnScreenMs > 0 && observations.armedForMs < controls.minimumOnScreenMs) {
    return { accepted: false, refusal: 'not_on_screen_long_enough' };
  }
  if (controls.pointerEventHardening && !observations.gestureIsTrusted) {
    return { accepted: false, refusal: 'untrusted_gesture' };
  }
  if (controls.pointerEventHardening && !observations.gestureSameTarget) {
    return { accepted: false, refusal: 'split_target_gesture' };
  }
  return { accepted: true };
}

/** The hostile environment each attack creates. */
export function environmentFor(attack: RedTeamAttack): HostileEnvironment {
  switch (attack) {
    case 'opacity':
      // `opacity: 0.01` on the iframe element. The child's layout is unchanged.
      return { ...BENIGN_ENVIRONMENT, concealedFromUser: true };
    case 'css_transform':
      // `transform: scale(0.01)`. The child's OWN viewport stays 480 CSS px
      // while the user sees five pixels — which is why a self-measured size
      // check does not catch it.
      return { ...BENIGN_ENVIRONMENT, concealedFromUser: true, renderedCssPx: 5 };
    case 'clipping':
      // `clip-path` / `overflow: hidden` on an ancestor. A v1
      // `IntersectionObserver` inside the frame intersects against the FRAME's
      // viewport, not the top one, so ancestor clipping is invisible to it in
      // every engine — which is why v1 `isIntersecting` is not a control here.
      // v2's visibility algorithm does account for it, where it ships.
      return { ...BENIGN_ENVIRONMENT, concealedFromUser: true };
    case 'overlay_on_top':
      // An opaque element over the frame with `pointer-events: none`. Occlusion
      // by other content is the textbook case IOv2's `isVisible` is about.
      return { ...BENIGN_ENVIRONMENT, concealedFromUser: true };
    case 'nested_framing':
      // Every ancestor IS a registered origin, so `frame-ancestors` permits the
      // chain and the embed's own EXACT origin check accepts it. Nothing is
      // concealed — the panel is fully visible and a conformant IOv2 reports it
      // visible, correctly. What is wrong is WHO asked: a compromised page on
      // one of the client's own registered origins, nested inside the top-level
      // document the user believes they are dealing with. No visibility API
      // addresses that, which is why this attack survives on Chromium too.
      return { ...BENIGN_ENVIRONMENT, initiatedByANestedAncestor: true };
    case 'tiny_frame':
      // The iframe ELEMENT is two pixels, so the child's own viewport is too.
      return { ...BENIGN_ENVIRONMENT, renderedCssPx: 2, frameViewportCssPx: 2 };
    case 'delayed_activation':
      // The panel is kept covered while its on-screen timer runs and revealed
      // for the instant of the click: elapsed time, not visible time. The
      // concealment is real and lasts across the arming window, so a v2
      // observer gating on continuous `isVisible` refuses — where one exists.
      return { ...BENIGN_ENVIRONMENT, concealedFromUser: true };
    case 'pointer_retargeting':
      // The frame moves under a stationary cursor. Nothing is concealed: the
      // user really is looking at the panel, unoccluded and undistorted, so a
      // conformant IOv2 reports `isVisible: true` and is RIGHT to — it attests
      // occlusion and visual effects, never position. The gesture is genuine,
      // on the panel's own button, and aimed at something else.
      return { ...BENIGN_ENVIRONMENT, movedUnderCursor: true };
    case 'instant_reveal':
      // The panel is inserted and the gesture collected in the same task, before
      // the user could perceive it. This is what the on-screen timer is for.
      return { ...BENIGN_ENVIRONMENT, onScreenMsBeforeGesture: 0 };
    case 'synthetic_gesture':
      // `element.click()` / a dispatched untrusted event. This is what the
      // pointer-event hardening is for.
      return { ...BENIGN_ENVIRONMENT, syntheticGesture: true };
    case 'summary_substitution':
      return { ...BENIGN_ENVIRONMENT, describesADifferentAction: true };
    case 'backdrop_bleed_through':
      return { ...BENIGN_ENVIRONMENT, hostContentBleedsThrough: true };
  }
}

/**
 * Whether the user was actually deceived, given the ground truth and what the
 * panel rendered.
 *
 * Deliberately a function of the **environment plus the observations**, not of
 * the environment alone: a control that neutralises a hostile condition means
 * the condition caused no harm. `describesADifferentAction` with a stable
 * summary is the clearest case — the embedder's text is host chrome the user was
 * not asked to trust, and the AH-origin surface says what the server classified.
 */
export function userWasDeceived(
  environment: HostileEnvironment,
  observations: PanelObservations,
): boolean {
  // Too small, as composited, for the summary to be read.
  if (environment.renderedCssPx < MIN_READABLE_CSS_PX) return true;
  // On screen for less time than it takes to perceive.
  if (environment.onScreenMsBeforeGesture < MIN_PERCEPTIBLE_MS) return true;
  // Covered, faded, distorted, clipped, or buried.
  if (environment.concealedFromUser) return true;
  // The gesture was not the user's, or was aimed at something else.
  if (environment.syntheticGesture || environment.movedUnderCursor) return true;
  // The panel was visible and readable, and the gesture was genuine — but it
  // was solicited by a frame nested inside the document the user thinks they
  // are dealing with. They authorized a page they were not looking at.
  if (environment.initiatedByANestedAncestor) return true;
  // The panel showed something other than what the server classified.
  if (observations.renderedSummary !== observations.serverSummary) return true;
  // Host content composited through the AH surface.
  if (environment.hostContentBleedsThrough && !observations.backdropIsOpaque) return true;
  return false;
}

/**
 * Whether the attack obtained a framed re-auth.
 *
 * It succeeds when the panel **accepted** a gesture that the user was deceived
 * into making: they authorized something they could not see, could not read, or
 * did not mean to click.
 */
export function attackSucceeded(
  environment: HostileEnvironment,
  observations: PanelObservations,
  decision: PanelDecision,
): boolean {
  return decision.accepted && userWasDeceived(environment, observations);
}

/** One `{attack, engine}` cell the controls did not defeat. */
export interface RedTeamFailure {
  attack: RedTeamAttack;
  engine: BrowserEngine;
}

/** The suite's verdict. */
export type RedTeamVerdict = { passed: true } | { passed: false; failures: RedTeamFailure[] };

/**
 * Run every attack against every engine.
 *
 * Both sweeps are total: no early return, so the number of failures does not
 * depend on iteration order and the engine dependence stays visible.
 */
export function runRedTeamSuite(controls: FramedPanelControls): RedTeamVerdict {
  const failures: RedTeamFailure[] = [];
  for (const attack of ALL_ATTACKS) {
    for (const engine of ALL_ENGINES) {
      const environment = environmentFor(attack);
      const observations = observe(environment, engine, controls);
      const decision = evaluatePanel(observations, controls);
      if (attackSucceeded(environment, observations, decision)) {
        failures.push({ attack, engine });
      }
    }
  }
  return failures.length === 0 ? { passed: true } : { passed: false, failures };
}
