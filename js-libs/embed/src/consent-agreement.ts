/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The **agreement witness** (TPWI M27; M14 residual 1).
 *
 * # Why a witness and not a call
 *
 * M14 shipped the comparison — `@agent-harbor/embed-protocol`'s
 * `manifestAgreementDefects` — and nothing in `@agent-harbor/embed` called it.
 * The honest statement in M14's own residual was that the check *"exists, is
 * tested, is reachable in three lines, and is optional"*, and a layer whose
 * agreement check is optional is a layer some sites will run without.
 *
 * Adding a call from {@link initSiteEnforcement} would close that for the one
 * path that goes through `init`. It would not close the path a site takes when it
 * constructs {@link SiteEnforcementLayer} itself — which M13's public API allowed
 * and every one of its own fixtures did. So the fix is the pattern this campaign
 * already uses for the executor-confidentiality labels
 * (`platform/crates/ah-platform-api/src/third_party/executor_label.rs`): the
 * check's result is a **value with no public constructor**, and the thing that
 * needs the check takes that value as an argument.
 *
 * {@link ConsentAgreement} is that value. Its minting token
 * (`AGREEMENT_MINT`) is a module-private `unique symbol`, so:
 *
 * * a caller outside this module cannot *name* the token — `typeof AGREEMENT_MINT`
 *   is not exported, so `new ConsentAgreement(…)` is a **compile error**; and
 * * a caller that reaches the constructor anyway (untyped JavaScript, a cast)
 *   gets a `TypeError` rather than a witness, because the constructor compares
 *   the token by identity.
 *
 * The only producer is {@link mintConsentAgreement}, which this module exports to
 * its siblings and `src/index.ts` does **not** re-export — and the package's
 * `exports` map carries only `"."`, so a deep import of this file is refused by
 * Node's own resolution rather than by convention.
 *
 * Consequently "hold a `SiteEnforcementLayer`" and "the frozen manifest agrees
 * with the consented one" are the same fact. There is no third state.
 */

import type { ConsentedManifestView } from '@agent-harbor/embed-protocol';

/**
 * The minting token.
 *
 * Module-private on purpose: it is not exported, so its type cannot be written
 * down anywhere else and {@link ConsentAgreement}'s constructor is unreachable
 * from outside this file at compile time.
 */
const AGREEMENT_MINT: unique symbol = Symbol('@agent-harbor/embed consent agreement');

/**
 * Proof that a consented manifest document was read and agreed with the
 * manifest the site froze.
 *
 * Carries the consented view it agreed against, so a surface can log the exact
 * canonical bytes `tool_manifest_hash` was taken over rather than re-deriving
 * them.
 */
export class ConsentAgreement {
  readonly #consented: ConsentedManifestView;

  /**
   * Not callable from outside this module: `AGREEMENT_MINT` is private, so the
   * first parameter's type cannot be satisfied by any other caller. The runtime
   * identity check is the second half, for a JavaScript caller with no types.
   */
  constructor(token: typeof AGREEMENT_MINT, consented: ConsentedManifestView) {
    if (token !== AGREEMENT_MINT) {
      throw new TypeError(
        'ConsentAgreement is not constructible: obtain one from initSiteEnforcement(), which ' +
          'mints it only after the consented manifest and the site’s declaration agree',
      );
    }
    this.#consented = consented;
  }

  /**
   * Whether `value` is a genuine agreement minted by this module.
   *
   * **Unforgeable, and that is the point.** The test is a private-field
   * presence check (`#consented in value`), which only succeeds for objects
   * this class actually constructed. A caller cannot satisfy it with a literal,
   * a `Object.create(ConsentAgreement.prototype)`, a `Proxy`, or a class that
   * copies the shape — private fields are not reachable from outside the class
   * body, so there is nothing to imitate. `instanceof` would be weaker: a
   * forged prototype chain passes it.
   *
   * Why it exists: {@link ConsentAgreement}'s own constructor already refuses a
   * caller without the mint token, so **TypeScript** callers cannot reach
   * {@link SiteEnforcementLayer} without going through
   * `initSiteEnforcement`. But a layer built from untyped JavaScript received
   * whatever object was passed and enforced happily — measured, it answered
   * `invoke → {allowed: true}`. M14 residual 1 exists precisely because an
   * *optional* agreement check is one some sites will not run, and a
   * compile-time-only guarantee reintroduces that for every plain-JavaScript
   * consumer of `@agent-harbor/embed`. Recorded as M27 residual 3 and closed
   * here.
   */
  static holds(value: unknown): value is ConsentAgreement {
    return typeof value === 'object' && value !== null && #consented in value;
  }

  /** The consented manifest this agreement was established against. */
  get consented(): ConsentedManifestView {
    return this.#consented;
  }

  /** The canonical bytes `tool_manifest_hash` is taken over. */
  get canonicalJson(): string {
    return this.#consented.canonicalJson;
  }
}

/**
 * Mint an agreement. Internal to this package — `src/index.ts` does not
 * re-export it, and the package's `exports` map has no subpath that reaches this
 * file.
 */
export function mintConsentAgreement(consented: ConsentedManifestView): ConsentAgreement {
  return new ConsentAgreement(AGREEMENT_MINT, consented);
}
