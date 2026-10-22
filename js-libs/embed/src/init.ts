/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * **Initialization of the site-side enforcement layer** (TPWI M27; M14
 * residual 1).
 *
 * # What this closes
 *
 * M13 shipped the enforcement layer; M14 shipped the comparison that says
 * whether the manifest the layer freezes is the manifest consent displayed. The
 * two were never joined, because joining them needed a `package.json` dependency
 * on `@agent-harbor/embed-protocol`, a `yarn.lock` update and a build-order
 * change that M14 declined. All three are made here, and the comparison is no
 * longer something a site *may* run:
 *
 * * {@link initSiteEnforcement} is the only producer of a
 *   {@link ConsentAgreement}, and `SiteEnforcementLayer`'s constructor requires
 *   one. A site cannot enforce a manifest it has not compared.
 * * A site that supplies **no** consented document is **refused**. It does not
 *   fall back to its own declaration — "I did not say what consent showed" is
 *   exactly the state the residual is about, and treating absence as agreement
 *   would reinstate the opt-in with a different spelling.
 * * The refusal is driven from `AGREEMENT_DEFECT_KINDS`
 *   ({@link AGREEMENT_DEFECT_DISPOSITION}), so a defect kind added to
 *   `@agent-harbor/embed-protocol` later has **no default** here: the
 *   `Record` is exhaustive over the union (a new kind is a compile error),
 *   {@link assertEveryAgreementDefectKindIsDispositioned} compares its keys to
 *   the exported list **in both directions** at module load, and
 *   {@link agreementDefectDisposition} throws on an unknown kind rather than
 *   returning a permissive fallback.
 *
 * # Order, and the effect that makes it observable
 *
 * The missing-document refusal runs **before anything reads the site's
 * declaration**. That is not cosmetic: the sequence "freeze the site's manifest,
 * then notice there is no consent document" produces a frozen manifest that a
 * later edit could hand out. Reordering the two returns the same refusal value,
 * so the ordering is pinned by a **resource** instead — the test supplies
 * `manifest.tools` as a counting getter and requires **zero** reads on the
 * no-document path and at least one on the agreeing path.
 */

import {
  AGREEMENT_DEFECT_KINDS,
  manifestAgreementDefects,
  readConsentedManifest,
  type ConsentedManifestView,
  type ManifestAgreementDefect,
} from '@agent-harbor/embed-protocol';

import { mintConsentAgreement, type ConsentAgreement } from './consent-agreement.js';
import {
  SiteEnforcementLayer,
  freezeToolManifest,
  type Clock,
  type FrozenToolManifest,
  type ManifestDefect,
  type ToolManifest,
} from './enforcement.js';

/**
 * What initialization does about one kind of agreement defect.
 *
 * One variant today. It is an enum rather than a `boolean` so that adding a
 * disposition later ("warn", "refuse the tool but keep the rest") is a change to
 * this type, which every arm must then answer, rather than an inversion of a
 * bare flag.
 */
export type AgreementDefectDisposition = 'refuses_initialization';

/**
 * The disposition of **every** defect kind the comparison can report.
 *
 * `Record<ManifestAgreementDefect['kind'], …>` is exhaustive over the union, so a
 * kind added to `@agent-harbor/embed-protocol` without a disposition here is a
 * **compile error**. That is the half the type system can carry. The half it
 * cannot — a kind added to the union *and* to this table but dropped from
 * `AGREEMENT_DEFECT_KINDS`, or the reverse — is carried by
 * {@link assertEveryAgreementDefectKindIsDispositioned}.
 */
export const AGREEMENT_DEFECT_DISPOSITION: Readonly<
  Record<ManifestAgreementDefect['kind'], AgreementDefectDisposition>
> = Object.freeze({
  consented_manifest_unreadable: 'refuses_initialization',
  consented_parameter_not_enforced: 'refuses_initialization',
  consented_tool_not_enforced: 'refuses_initialization',
  parameter_not_consented: 'refuses_initialization',
  required_flag_disagrees: 'refuses_initialization',
  tool_not_consented: 'refuses_initialization',
  type_disagrees: 'refuses_initialization',
});

/**
 * An agreement defect kind this package has no disposition for.
 *
 * Thrown rather than defaulted. A default is how a newly-added defect kind
 * becomes a silently-permitted disagreement: the comparison reports it, nothing
 * maps it to a refusal, and the layer initializes against a manifest consent
 * never showed.
 */
export class UndispositionedAgreementDefectKind extends Error {
  /** The kind that has no disposition. */
  readonly kind: string;

  constructor(kind: string) {
    super(
      `the agreement defect kind \`${kind}\` has no disposition in ` +
        'AGREEMENT_DEFECT_DISPOSITION, so initialization cannot decide whether it is ' +
        'disqualifying; add it there rather than letting it default',
    );
    this.name = 'UndispositionedAgreementDefectKind';
    this.kind = kind;
  }
}

/**
 * The disposition of `kind`, or a throw.
 *
 * No `??`, no `default:` arm, no `as` on the lookup result — the three shapes a
 * later kind would quietly flow through.
 */
export function agreementDefectDisposition(kind: string): AgreementDefectDisposition {
  if (!Object.prototype.hasOwnProperty.call(AGREEMENT_DEFECT_DISPOSITION, kind)) {
    throw new UndispositionedAgreementDefectKind(kind);
  }
  return AGREEMENT_DEFECT_DISPOSITION[kind as ManifestAgreementDefect['kind']];
}

/**
 * Assert the disposition table and `AGREEMENT_DEFECT_KINDS` are the same set, in
 * **both** directions.
 *
 * Called at module load with its defaults, so a mismatch is an import failure
 * rather than a refusal that silently stops firing. One direction catches a kind
 * the protocol package added and this one has not dispositioned; the other
 * catches a disposition for a kind that no longer exists, which is a stale
 * refusal reading as coverage.
 *
 * The two lists are **parameters** with the module's own as defaults, because
 * this unit's prediction exercise found that neither direction was reachable by
 * a test: the suite compared the two real lists itself, so deleting either half
 * of this function changed nothing any assertion could see — a correct check
 * nothing observes. Passing a deliberately stale pair is what makes each half a
 * tested half.
 */
export function assertEveryAgreementDefectKindIsDispositioned(
  dispositions: Readonly<Record<string, AgreementDefectDisposition>> = AGREEMENT_DEFECT_DISPOSITION,
  declaredKinds: readonly string[] = AGREEMENT_DEFECT_KINDS,
): void {
  const dispositioned = [...Object.keys(dispositions)].sort();
  const declared = [...declaredKinds].sort();
  const missingDisposition = declared.filter(kind => !dispositioned.includes(kind));
  const staleDisposition = dispositioned.filter(kind => !declared.includes(kind));
  if (missingDisposition.length > 0 || staleDisposition.length > 0) {
    throw new Error(
      '@agent-harbor/embed and @agent-harbor/embed-protocol disagree about the agreement ' +
        `defect kinds: ${missingDisposition.length} declared but undispositioned ` +
        `(${missingDisposition.join(', ')}), ${staleDisposition.length} dispositioned but no ` +
        `longer declared (${staleDisposition.join(', ')})`,
    );
  }
}

assertEveryAgreementDefectKindIsDispositioned();

/** What a site hands {@link initSiteEnforcement}. */
export interface SiteEnforcementInit {
  /** The tool manifest the site declares and wants frozen. */
  readonly manifest: ToolManifest;
  /**
   * The consented manifest document — the bytes `tool_manifest_hash` was taken
   * over, as the grant carries them.
   *
   * Required. There is no overload without it, and an empty or blank string is a
   * refusal rather than "no constraint".
   */
  readonly consentedManifestDocument: string;
  /** A monotonic clock, injected so the rate limiter is testable. */
  readonly clock?: Clock;
}

/** Why initialization refused. */
export type SiteEnforcementInitRefusal =
  /**
   * No consented manifest document was supplied.
   *
   * The site is **not** initialized against its own declaration. This is the
   * residual's core: a layer that falls back to the site's declaration when
   * consent is absent enforces whatever the site says, which is the state the
   * agreement check exists to end.
   */
  | { readonly kind: 'no_consented_manifest_document' }
  /** The site's own manifest cannot be frozen at all (M13's taxonomy). */
  | { readonly kind: 'manifest_not_enforceable'; readonly defects: readonly ManifestDefect[] }
  /** The frozen manifest and the consented one disagree. */
  | {
      readonly kind: 'manifest_disagrees_with_consent';
      readonly defects: readonly ManifestAgreementDefect[];
    };

/** A layer that has been initialized against a consented manifest. */
export interface InitializedSiteEnforcement {
  /** The enforcement layer. */
  readonly layer: SiteEnforcementLayer;
  /** The frozen manifest it enforces. */
  readonly frozen: FrozenToolManifest;
  /** The consented manifest it agreed with. */
  readonly consented: ConsentedManifestView;
  /** The witness the layer was constructed from. */
  readonly agreement: ConsentAgreement;
}

/**
 * Initialize the site-side enforcement layer, or refuse.
 *
 * The production entry point: the only producer of a {@link ConsentAgreement},
 * and therefore the only way to obtain a `SiteEnforcementLayer`.
 */
export function initSiteEnforcement(
  init: SiteEnforcementInit,
):
  | { readonly ok: true; readonly initialized: InitializedSiteEnforcement }
  | { readonly ok: false; readonly refusal: SiteEnforcementInitRefusal } {
  // FIRST, before anything reads `init.manifest`. A site with no consent
  // document is refused; it is never initialized against its own declaration.
  const document = init.consentedManifestDocument;
  if (typeof document !== 'string' || document.trim().length === 0) {
    return { ok: false, refusal: { kind: 'no_consented_manifest_document' } };
  }

  const frozen = freezeToolManifest(init.manifest);
  if (!frozen.ok) {
    return { ok: false, refusal: { kind: 'manifest_not_enforceable', defects: frozen.defects } };
  }

  // Through the SHARED canonicalizing parser, so the effective manifest compared
  // against is the one the grammar defines rather than one re-derived here.
  const consented = readConsentedManifest(document);
  if (!consented.ok) {
    const blocking = disqualifying(consented.defects);
    // `readConsentedManifest` reports only `consented_manifest_unreadable`, which
    // is dispositioned `refuses_initialization` — so this is never empty today.
    // It is still filtered rather than assumed, because a later kind returned
    // from this path must go through the same table as every other.
    return { ok: false, refusal: { kind: 'manifest_disagrees_with_consent', defects: blocking } };
  }

  const defects = disqualifying(
    manifestAgreementDefects(frozen.frozen.manifest.tools, consented.view),
  );
  if (defects.length > 0) {
    return { ok: false, refusal: { kind: 'manifest_disagrees_with_consent', defects } };
  }

  const agreement = mintConsentAgreement(consented.view);
  return {
    ok: true,
    initialized: {
      layer: new SiteEnforcementLayer(frozen.frozen, agreement, init.clock),
      frozen: frozen.frozen,
      consented: consented.view,
      agreement,
    },
  };
}

/** The defects whose disposition refuses initialization. */
function disqualifying(
  defects: readonly ManifestAgreementDefect[],
): readonly ManifestAgreementDefect[] {
  return defects.filter(
    defect => agreementDefectDisposition(defect.kind) === 'refuses_initialization',
  );
}
