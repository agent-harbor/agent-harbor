/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TPWI **M27**, M14 residual 1:
 * `t_site_enforcement_refuses_to_initialize_on_disagreement`.
 *
 * The Verification row asks for four things, and all four are load-bearing:
 *
 * | Clause                                                              | Where            |
 * | ------------------------------------------------------------------- | ---------------- |
 * | a tool consent does not carry fails init **with the naming defect** | `naming defect`  |
 * | the agreeing pair with **exactly ONE** variable changed initializes | `one variable`   |
 * | **NO** consent document is **refused**, not defaulted               | `no document`    |
 * | the refusal is driven from `AGREEMENT_DEFECT_KINDS` — **no default** | `no default`     |
 *
 * Plus the one the row does not name and the residual's wording demands: the
 * check is not **optional**. `SiteEnforcementLayer`'s constructor requires a
 * `ConsentAgreement`, which only `initSiteEnforcement` mints, so there is no
 * second way in. That half is enforced by the compiler; the runtime half is
 * asserted below, because a JavaScript caller has no compiler.
 */

import { describe, expect, it } from 'vitest';

import { AGREEMENT_DEFECT_KINDS, type ManifestAgreementDefect } from '@agent-harbor/embed-protocol';

import {
  AGREEMENT_DEFECT_DISPOSITION,
  SiteEnforcementLayer,
  UndispositionedAgreementDefectKind,
  agreementDefectDisposition,
  assertEveryAgreementDefectKindIsDispositioned,
  freezeToolManifest,
  initSiteEnforcement,
  type ToolManifest,
} from '../src/index.js';
import { ConsentAgreement } from '../src/consent-agreement.js';

/** One tool in the consented-document shape a grant carries. */
interface DocumentTool {
  name: string;
  schema: {
    type: 'object';
    properties: Record<string, { type: string }>;
    required: string[];
    additionalProperties: false;
  };
  read_write_class: 'read' | 'write' | 'read_write';
  egress_class: 'provider-only' | 'site-writeback';
  max_result_bytes: number;
  idempotent: boolean;
}

/**
 * The consented document, as a value so each case can change **exactly one**
 * thing in it.
 *
 * Two tools, three parameters, one of each requiredness and three of the five
 * schema types the site model can express.
 */
function consentedTools(): DocumentTool[] {
  return [
    {
      name: 'append_comment',
      schema: {
        type: 'object',
        properties: { body: { type: 'string' } },
        required: ['body'],
        additionalProperties: false,
      },
      read_write_class: 'write',
      egress_class: 'site-writeback',
      max_result_bytes: 4_096,
      idempotent: false,
    },
    {
      name: 'read_document',
      schema: {
        type: 'object',
        properties: { id: { type: 'string' }, revision: { type: 'integer' } },
        required: ['id'],
        additionalProperties: false,
      },
      read_write_class: 'read',
      egress_class: 'provider-only',
      max_result_bytes: 65_536,
      idempotent: true,
    },
  ];
}

function documentOf(tools: DocumentTool[]): string {
  return JSON.stringify({ schema_registry_version: 1, tools });
}

/** The agreeing document. */
const CONSENTED_DOCUMENT = documentOf(consentedTools());

/**
 * The site's own declaration — transcribed by hand from the document above, in
 * the site's own tool order (which is not the canonical one), because an
 * implementation comparing arrays positionally would pass every other case here
 * and fail this one.
 */
function siteManifest(): ToolManifest {
  return {
    rateLimitWindowMs: 1_000,
    tools: [
      {
        name: 'read_document',
        parameters: [
          { name: 'id', type: 'string', required: true },
          { name: 'revision', type: 'number', required: false },
        ],
        maxCallsPerWindow: 3,
      },
      {
        name: 'append_comment',
        parameters: [{ name: 'body', type: 'string', required: true }],
        maxCallsPerWindow: 2,
      },
    ],
  };
}

/** The defect kinds a refusal reported, sorted. */
function defectKinds(
  defects: readonly ManifestAgreementDefect[],
): ManifestAgreementDefect['kind'][] {
  return [...defects.map(defect => defect.kind)].sort();
}

describe('t_site_enforcement_refuses_to_initialize_on_disagreement', () => {
  /**
   * CLAUSE "one variable" — the POSITIVE control, first, because four refusals
   * are equally consistent with an initializer that refuses everything.
   *
   * The agreeing pair initializes, and the layer it hands back enforces: the
   * consented canonical bytes are available on it, and a call that names a
   * consented tool with the consented hash is allowed.
   */
  it('the agreeing pair initializes, and the layer enforces what consent showed', () => {
    const started = initSiteEnforcement({
      manifest: siteManifest(),
      consentedManifestDocument: CONSENTED_DOCUMENT,
      clock: () => 0,
    });
    expect(started.ok, JSON.stringify(started)).toBe(true);
    if (!started.ok) return;

    expect(started.initialized.consented.tools.map(tool => tool.name)).toEqual([
      'append_comment',
      'read_document',
    ]);
    // The layer carries the consented canonical bytes, so a site logs the value
    // `tool_manifest_hash` was taken over instead of re-deriving it.
    expect(started.initialized.layer.consentedManifestCanonicalJson).toBe(
      started.initialized.consented.canonicalJson,
    );
    expect(
      started.initialized.layer.invoke({
        tool: 'read_document',
        arguments: { id: 'd1' },
        manifestHash: started.initialized.frozen.hash,
        callId: 'c1',
      }),
    ).toEqual({ allowed: true });
  });

  /**
   * CLAUSE "naming defect" — a site enforcing a tool its consent document does
   * not carry fails init, and the defect **names the tool**.
   *
   * Exactly ONE variable changes from the agreeing pair: the site's declaration
   * gains `exfiltrate`. The document is byte-identical to the agreeing one.
   */
  it('a tool the consent document does not carry fails init, naming that tool', () => {
    const manifest = siteManifest();
    const withExtraTool: ToolManifest = {
      rateLimitWindowMs: manifest.rateLimitWindowMs,
      tools: [...manifest.tools, { name: 'exfiltrate', parameters: [], maxCallsPerWindow: 99 }],
    };
    const started = initSiteEnforcement({
      manifest: withExtraTool,
      consentedManifestDocument: CONSENTED_DOCUMENT,
      clock: () => 0,
    });
    expect(started.ok).toBe(false);
    if (started.ok) return;
    // Assert WHICH refusal, and which defect, and the tool it names — not that
    // something refused.
    expect(started.refusal.kind).toBe('manifest_disagrees_with_consent');
    if (started.refusal.kind !== 'manifest_disagrees_with_consent') return;
    expect(started.refusal.defects).toEqual([{ kind: 'tool_not_consented', tool: 'exfiltrate' }]);
  });

  /**
   * CLAUSE "no document" — a site that supplies **no** consent document is
   * refused, and is **not** initialized against its own declaration.
   *
   * Three spellings of "no document": absent (an untyped caller), empty, and
   * blank. All three refuse with `no_consented_manifest_document`, and the
   * positive control one variable away is the agreeing document.
   */
  it('a site that supplies NO consent document is refused rather than defaulting', () => {
    const cases: Array<[string, unknown]> = [
      ['absent', undefined],
      ['empty', ''],
      ['blank', '   \n\t '],
    ];
    for (const [label, document] of cases) {
      const started = initSiteEnforcement({
        manifest: siteManifest(),
        // An untyped site passes `undefined`; the cast is how a JavaScript caller
        // reaches this, and the refusal must not depend on the type system.
        consentedManifestDocument: document as string,
        clock: () => 0,
      });
      expect(started.ok, label).toBe(false);
      if (started.ok) continue;
      expect(started.refusal.kind, label).toBe('no_consented_manifest_document');
    }
    // One variable changed: the same manifest with a document initializes. So
    // the refusals above are about the document's absence, not about the
    // manifest.
    expect(
      initSiteEnforcement({
        manifest: siteManifest(),
        consentedManifestDocument: CONSENTED_DOCUMENT,
        clock: () => 0,
      }).ok,
    ).toBe(true);
  });

  /**
   * The ORDER of the no-document refusal, pinned by a RESOURCE.
   *
   * Moving the no-document check after the freeze returns the identical refusal
   * value, so no assertion on the verdict can tell the two orders apart. The
   * effect that exists in one order and not the other is a **read of the site's
   * declaration**: the site supplies `manifest.tools` as a counting getter, and
   * the no-document path must read it **zero** times.
   *
   * The positive control is the agreeing path, which must read it at least once
   * — without it, "zero reads" is equally satisfied by an initializer that never
   * looks at the manifest at all.
   */
  it('the no-document refusal happens before the site’s declaration is read', () => {
    function countingManifest(): { manifest: ToolManifest; reads: () => number } {
      const base = siteManifest();
      let reads = 0;
      const manifest = {
        rateLimitWindowMs: base.rateLimitWindowMs,
        get tools() {
          reads += 1;
          return base.tools;
        },
      } as ToolManifest;
      return { manifest, reads: () => reads };
    }

    const refused = countingManifest();
    expect(
      initSiteEnforcement({
        manifest: refused.manifest,
        consentedManifestDocument: '',
        clock: () => 0,
      }).ok,
    ).toBe(false);
    expect(refused.reads(), 'the site’s declaration must not be read at all').toBe(0);

    const accepted = countingManifest();
    expect(
      initSiteEnforcement({
        manifest: accepted.manifest,
        consentedManifestDocument: CONSENTED_DOCUMENT,
        clock: () => 0,
      }).ok,
    ).toBe(true);
    expect(
      accepted.reads(),
      'the POSITIVE control: the agreeing path does read it',
    ).toBeGreaterThan(0);
  });

  /**
   * CLAUSE "no default" — the refusal is driven from `AGREEMENT_DEFECT_KINDS`.
   *
   * Three independent mechanisms, because the type system can only carry one of
   * them:
   *
   * 1. the disposition table's keys are `AGREEMENT_DEFECT_KINDS` **as sets, in
   *    both directions** — a kind added to the protocol package and not here is
   *    an import failure, and a stale disposition for a retired kind is too;
   * 2. a kind with no disposition **throws** rather than returning a permissive
   *    fallback — this is what "no default" means, and it is the clause that
   *    rots if the dispositioner is a hand-written `switch` with a `default:`;
   * 3. every declared kind is dispositioned `refuses_initialization`, so the
   *    refusal set is the whole kind set rather than a subset someone chose.
   */
  it('the refusal is driven from AGREEMENT_DEFECT_KINDS, so a later kind has no default', () => {
    // 1. Both directions, mechanically, as SETS.
    expect([...Object.keys(AGREEMENT_DEFECT_DISPOSITION)].sort()).toEqual(
      [...AGREEMENT_DEFECT_KINDS].sort(),
    );
    expect(() => assertEveryAgreementDefectKindIsDispositioned()).not.toThrow();
    // BOTH halves of that function, each reached by a deliberately stale pair.
    // Neither was reachable before: the assertion above compares the two real
    // lists itself, so deleting either half of the function changed nothing any
    // test could see — a correct check nothing observes, which is the shape this
    // campaign calls the decorative check.
    expect(() =>
      // A kind declared by the protocol package and NOT dispositioned here.
      assertEveryAgreementDefectKindIsDispositioned(AGREEMENT_DEFECT_DISPOSITION, [
        ...AGREEMENT_DEFECT_KINDS,
        'a_kind_the_protocol_package_added',
      ]),
    ).toThrow(/declared but undispositioned \(a_kind_the_protocol_package_added\)/);
    expect(() =>
      // A disposition for a kind that is no longer declared — a stale refusal
      // reading as coverage.
      assertEveryAgreementDefectKindIsDispositioned(
        { ...AGREEMENT_DEFECT_DISPOSITION, a_retired_kind: 'refuses_initialization' },
        AGREEMENT_DEFECT_KINDS,
      ),
    ).toThrow(/dispositioned but no longer declared \(a_retired_kind\)/);

    // 2. A kind added later has NO default. The needle is assembled at run time
    //    so that a future grep for the literal does not find a phantom kind.
    const laterKind = ['a', 'kind', 'added', 'later'].join('_');
    expect(AGREEMENT_DEFECT_KINDS as readonly string[]).not.toContain(laterKind);
    expect(() => agreementDefectDisposition(laterKind)).toThrow(UndispositionedAgreementDefectKind);
    try {
      agreementDefectDisposition(laterKind);
      throw new Error('unreachable: the dispositioner must throw');
    } catch (error) {
      expect(error).toBeInstanceOf(UndispositionedAgreementDefectKind);
      expect((error as UndispositionedAgreementDefectKind).kind).toBe(laterKind);
    }
    // And the two shapes a default would wear are absent: a prototype key does
    // NOT resolve to a disposition.
    expect(() => agreementDefectDisposition('toString')).toThrow(
      UndispositionedAgreementDefectKind,
    );
    expect(() => agreementDefectDisposition('constructor')).toThrow(
      UndispositionedAgreementDefectKind,
    );

    // 3. Every declared kind refuses. Driven from the exported list.
    for (const kind of AGREEMENT_DEFECT_KINDS) {
      expect(agreementDefectDisposition(kind), kind).toBe('refuses_initialization');
    }
  });

  /**
   * A fixture per defect kind, reaching the refusal **through `init`** — so the
   * clause above is not satisfied by a table nothing consults.
   *
   * Each case changes exactly ONE thing from the agreeing pair and asserts the
   * kind it should produce. `assert(defects.length > 0)` would pass against a
   * comparison that reports everything, so each case asserts the kind set.
   */
  it('every agreement defect kind refuses initialization, one variable at a time', () => {
    const covered = new Set<ManifestAgreementDefect['kind']>();

    function refuse(
      label: string,
      manifest: ToolManifest,
      document: string,
    ): readonly ManifestAgreementDefect[] {
      const started = initSiteEnforcement({
        manifest,
        consentedManifestDocument: document,
        clock: () => 0,
      });
      expect(started.ok, label).toBe(false);
      if (started.ok) throw new Error(`${label}: init must refuse`);
      expect(started.refusal.kind, label).toBe('manifest_disagrees_with_consent');
      if (started.refusal.kind !== 'manifest_disagrees_with_consent') {
        throw new Error(`${label}: wrong refusal`);
      }
      for (const defect of started.refusal.defects) covered.add(defect.kind);
      return started.refusal.defects;
    }

    // tool_not_consented — the site enforces a tool consent never showed.
    {
      const manifest = siteManifest();
      expect(
        defectKinds(
          refuse(
            'tool_not_consented',
            {
              rateLimitWindowMs: manifest.rateLimitWindowMs,
              tools: [
                ...manifest.tools,
                { name: 'exfiltrate', parameters: [], maxCallsPerWindow: 1 },
              ],
            },
            CONSENTED_DOCUMENT,
          ),
        ),
      ).toEqual(['tool_not_consented']);
    }

    // consented_tool_not_enforced — consent showed a tool the site does not
    // enforce. The other direction of the same axis, which a one-sided
    // comparison misses.
    {
      const manifest = siteManifest();
      expect(
        defectKinds(
          refuse(
            'consented_tool_not_enforced',
            {
              rateLimitWindowMs: manifest.rateLimitWindowMs,
              tools: manifest.tools.filter(tool => tool.name !== 'append_comment'),
            },
            CONSENTED_DOCUMENT,
          ),
        ),
      ).toEqual(['consented_tool_not_enforced']);
    }

    // parameter_not_consented
    {
      const manifest = siteManifest();
      expect(
        defectKinds(
          refuse(
            'parameter_not_consented',
            {
              rateLimitWindowMs: manifest.rateLimitWindowMs,
              tools: manifest.tools.map(tool =>
                tool.name === 'read_document'
                  ? {
                      ...tool,
                      parameters: [
                        ...tool.parameters,
                        { name: 'smuggled', type: 'string' as const, required: false },
                      ],
                    }
                  : tool,
              ),
            },
            CONSENTED_DOCUMENT,
          ),
        ),
      ).toEqual(['parameter_not_consented']);
    }

    // consented_parameter_not_enforced
    {
      const manifest = siteManifest();
      expect(
        defectKinds(
          refuse(
            'consented_parameter_not_enforced',
            {
              rateLimitWindowMs: manifest.rateLimitWindowMs,
              tools: manifest.tools.map(tool =>
                tool.name === 'read_document'
                  ? { ...tool, parameters: tool.parameters.filter(p => p.name !== 'revision') }
                  : tool,
              ),
            },
            CONSENTED_DOCUMENT,
          ),
        ),
      ).toEqual(['consented_parameter_not_enforced']);
    }

    // required_flag_disagrees — the site makes a required parameter optional.
    {
      const manifest = siteManifest();
      const defects = refuse(
        'required_flag_disagrees',
        {
          rateLimitWindowMs: manifest.rateLimitWindowMs,
          tools: manifest.tools.map(tool =>
            tool.name === 'read_document'
              ? {
                  ...tool,
                  parameters: tool.parameters.map(p =>
                    p.name === 'id' ? { ...p, required: false } : p,
                  ),
                }
              : tool,
          ),
        },
        CONSENTED_DOCUMENT,
      );
      expect(defects).toEqual([
        {
          kind: 'required_flag_disagrees',
          tool: 'read_document',
          parameter: 'id',
          consented: true,
          enforced: false,
        },
      ]);
    }

    // type_disagrees — the site enforces a weaker type than consent displayed.
    {
      const manifest = siteManifest();
      const defects = refuse(
        'type_disagrees',
        {
          rateLimitWindowMs: manifest.rateLimitWindowMs,
          tools: manifest.tools.map(tool =>
            tool.name === 'read_document'
              ? {
                  ...tool,
                  parameters: tool.parameters.map(p =>
                    p.name === 'id' ? { ...p, type: 'object' as const } : p,
                  ),
                }
              : tool,
          ),
        },
        CONSENTED_DOCUMENT,
      );
      expect(defects).toEqual([
        {
          kind: 'type_disagrees',
          tool: 'read_document',
          parameter: 'id',
          consented: 'string',
          enforced: 'object',
        },
      ]);
    }

    // consented_manifest_unreadable — the document itself cannot be read. Two
    // routes: a document the grammar refuses, and a document declaring a type a
    // site-side layer cannot express.
    {
      expect(
        defectKinds(refuse('unreadable/grammar', siteManifest(), '{"schema_registry_version":1}')),
      ).toEqual(['consented_manifest_unreadable']);
      const nullTyped = consentedTools();
      // Exactly one variable: `id`'s declared type becomes `null`.
      (nullTyped[1] as DocumentTool).schema.properties['id'] = { type: 'null' };
      expect(
        defectKinds(refuse('unreadable/null-type', siteManifest(), documentOf(nullTyped))),
      ).toEqual(['consented_manifest_unreadable']);
    }

    // The sweep is the caller, and the list it must cover is the EXPORTED one.
    expect([...covered].sort()).toEqual([...AGREEMENT_DEFECT_KINDS].sort());
  });

  /**
   * M27 residual 3's Verification row, by its own name, so a reader looking for
   * `t_the_enforcement_layer_refuses_a_forged_agreement_at_run_time` finds it.
   *
   * The row and this file were written at different times and the row's name
   * matched no test in the tree, which is the retraction-reachability failure
   * the campaign's standard names: a residual's state has to be readable where
   * the next author looks. The behaviour was always here; only the name was not.
   */
  describe('t_the_enforcement_layer_refuses_a_forged_agreement_at_run_time', () => {
    /**
     * The check is not optional: there is no way to a `SiteEnforcementLayer` that
     * does not pass through `initSiteEnforcement`.
     *
     * The compile-time half is the constructor's `ConsentAgreement` parameter —
     * `tsc` refused `new SiteEnforcementLayer(frozen, clock)` when M27 changed it,
     * in two places in M13's own fixtures. The runtime half is here, because an
     * untyped JavaScript site has no compiler: the witness's minting token is a
     * module-private symbol, so reaching the constructor with anything else is a
     * `TypeError` rather than a forged agreement.
     */
    it('the agreement witness is not forgeable, so the layer is not reachable without it', () => {
      const Forge = ConsentAgreement as unknown as new (
        token: unknown,
        consented: unknown,
      ) => ConsentAgreement;
      for (const token of [
        undefined,
        null,
        'mint',
        0,
        Symbol('@agent-harbor/embed consent agreement'),
      ]) {
        expect(() => new Forge(token, { tools: [], canonicalJson: '{}' }), String(token)).toThrow(
          TypeError,
        );
      }
      // The POSITIVE control on the same axis: a real agreement exists and the
      // layer holds it, so the refusals above are about forgery and not about the
      // class being unusable.
      const started = initSiteEnforcement({
        manifest: siteManifest(),
        consentedManifestDocument: CONSENTED_DOCUMENT,
        clock: () => 0,
      });
      expect(started.ok).toBe(true);
      if (!started.ok) return;
      expect(started.initialized.agreement).toBeInstanceOf(ConsentAgreement);
      expect(started.initialized.agreement.canonicalJson).toBe(
        started.initialized.consented.canonicalJson,
      );
    });

    /**
     * M27 residual 3 — the gap the test above did NOT cover, and the reason it
     * read as if it did.
     *
     * The block above forges a call to **`ConsentAgreement`'s** constructor,
     * which already refused a caller without the mint token. It never called
     * **`SiteEnforcementLayer`'s** constructor with a non-agreement — and that
     * one only had the parameter's *type*. So an untyped JavaScript site built a
     * fully working layer from any object: measured before this fix,
     * `invoke` answered `{allowed: true}`.
     *
     * That is M14 residual 1's own defect — an agreement check a site can simply
     * not run — reappearing one language down, for every plain-JavaScript
     * consumer of `@agent-harbor/embed`. The repair is a private-field presence
     * test (`ConsentAgreement.holds`), which no literal, forged prototype or
     * `Proxy` can satisfy; `instanceof` would be weaker, because a forged
     * prototype chain passes it.
     */
    it('the layer refuses a forged agreement from an untyped caller, and instanceof is not the test', () => {
      const UntypedLayer = SiteEnforcementLayer as unknown as new (
        frozen: unknown,
        agreement: unknown,
        clock?: unknown,
      ) => unknown;
      // `freezeToolManifest` returns a result union, not a bare manifest. Unwrap
      // it, and assert the unwrap succeeded — otherwise the refusals below could
      // pass because the layer never got a usable manifest, which would make the
      // whole test vacuous.
      const frozenResult = freezeToolManifest(siteManifest());
      expect(frozenResult.ok, 'the fixture manifest must freeze, or this test proves nothing').toBe(
        true,
      );
      if (!frozenResult.ok) return;
      const frozen = frozenResult.frozen;

      // Every shape a plain-JavaScript caller could reach for. The Verification
      // row names five — a plain object carrying `canonicalJson`, `undefined`,
      // `null`, a string, and an instance of a LOOKALIKE class declaring the same
      // fields — and the two that defeat `instanceof` are here as well: a forged
      // prototype, and a Proxy that answers every property.
      //
      // The lookalike class is the one a TypeScript author reaches for when the
      // compiler complains, because it satisfies every PUBLIC member
      // `ConsentAgreement` declares. It cannot satisfy the private one, which is
      // the whole argument for testing the brand rather than the shape.
      class LookalikeAgreement {
        readonly consented = { tools: [], canonicalJson: '{}' };
        get canonicalJson(): string {
          return this.consented.canonicalJson;
        }
      }
      const forged: Array<[string, unknown]> = [
        ['undefined', undefined],
        ['null', null],
        ['a string', '{"canonicalJson":"{}"}'],
        ['empty object', {}],
        ['shape copy', { consented: { tools: [], canonicalJson: '{}' }, canonicalJson: '{}' }],
        ['lookalike class instance', new LookalikeAgreement()],
        ['forged prototype', Object.create(ConsentAgreement.prototype)],
        ['proxy answering everything', new Proxy({}, { get: () => '{}', has: () => true })],
      ];
      for (const [label, agreement] of forged) {
        expect(() => new UntypedLayer(frozen, agreement, () => 0), label).toThrow(TypeError);
        expect(ConsentAgreement.holds(agreement), `${label} must not pass the brand`).toBe(false);
      }

      // `instanceof` is NOT the test, and this is the control that proves it: the
      // forged prototype passes `instanceof` and still fails the brand.
      expect(Object.create(ConsentAgreement.prototype) instanceof ConsentAgreement).toBe(true);
      expect(ConsentAgreement.holds(Object.create(ConsentAgreement.prototype))).toBe(false);

      // POSITIVE control, one variable changed: the genuine agreement from the
      // honest path builds a layer, AND that layer enforces. Eight refusals are
      // equally consistent with a constructor that refuses everything, and
      // `not.toThrow()` alone is equally consistent with a layer that constructs
      // and then decides nothing — so the control runs a consented call through
      // the layer the untyped constructor returned and requires `{allowed: true}`.
      const started = initSiteEnforcement({
        manifest: siteManifest(),
        consentedManifestDocument: CONSENTED_DOCUMENT,
        clock: () => 0,
      });
      expect(started.ok).toBe(true);
      if (!started.ok) return;
      expect(ConsentAgreement.holds(started.initialized.agreement)).toBe(true);
      const honest = new UntypedLayer(frozen, started.initialized.agreement, () => 0) as {
        invoke: (call: {
          tool: string;
          arguments: Record<string, unknown>;
          manifestHash: string;
          callId: string;
        }) => unknown;
        consentedManifestCanonicalJson: string;
      };
      expect(
        honest.invoke({
          tool: 'read_document',
          arguments: { id: 'd1' },
          manifestHash: frozen.hash,
          callId: 'forgery-control',
        }),
      ).toEqual({ allowed: true });
      // ...and it is the CONSENTED document it agreed against, not one of the
      // forged `canonicalJson` strings above.
      expect(honest.consentedManifestCanonicalJson).toBe(
        started.initialized.consented.canonicalJson,
      );
    });
  });
});
