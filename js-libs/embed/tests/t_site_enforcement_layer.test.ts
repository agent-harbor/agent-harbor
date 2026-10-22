/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TPWI **M13** deliverable 6: the site-side enforcement layer.
 *
 * Spec lines 3121-3126 list six obligations, and each one is a **check** here
 * rather than a published intention:
 *
 * | Obligation                                      | The check                                |
 * | ----------------------------------------------- | ---------------------------------------- |
 * | freezes the tool manifest                       | `freezeToolManifest` deep-freezes a copy  |
 * | validates call schemas                          | required/unknown/typed argument refusals  |
 * | rejects unregistered tools                      | `unregistered_tool`                       |
 * | rate-limits calls                               | `rate_limited`, with a window that rolls  |
 * | logs tool invocations for the site              | every call, accepted and refused          |
 * | refuses a call not matching the initialized hash | `manifest_hash_mismatch`                 |
 *
 * Plus the axis none of those six is about: what hostile **arguments** do to the
 * page. The embed supplies them, so the walk is bounded, iterative and
 * cycle-safe, and the probes below drive it through the public entry point.
 */

import { describe, expect, it } from 'vitest';

import {
  ARGUMENT_LIMITS,
  canonicalManifest,
  checkArgumentBounds,
  freezeToolManifest,
  initSiteEnforcement,
  manifestHash,
  type SiteEnforcementLayer,
  type ToolDescriptor,
  type ToolManifest,
} from '../src/index.js';

const MANIFEST: ToolManifest = {
  rateLimitWindowMs: 1000,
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
      name: 'list_documents',
      parameters: [{ name: 'filter', type: 'object', required: false }],
      maxCallsPerWindow: 2,
    },
  ],
};

/**
 * The consented manifest document for {@link MANIFEST} — the same two tools, in
 * the document shape a grant carries, **transcribed by hand** rather than
 * derived from `MANIFEST`.
 *
 * It exists because M27 made the enforcement layer unobtainable without a
 * {@link ConsentAgreement}: there is no `new SiteEnforcementLayer(frozen, clock)`
 * any more, which is the whole point of M14 residual 1 — the comparison is not
 * something a site may choose to run. Transcribing rather than generating is
 * deliberate: a document derived from `MANIFEST` would agree with it by
 * construction and would stop being a second source.
 *
 * `revision` is declared `integer` because the manifest grammar has no `number`;
 * the site's `number` and the document's `integer` name the same set of values
 * over this grammar, and `@agent-harbor/embed-protocol` maps one to the other.
 */
const CONSENTED_DOCUMENT = JSON.stringify({
  schema_registry_version: 1,
  tools: [
    {
      name: 'list_documents',
      schema: {
        type: 'object',
        properties: { filter: { type: 'object' } },
        required: [],
        additionalProperties: false,
      },
      read_write_class: 'read',
      egress_class: 'provider-only',
      max_result_bytes: 65_536,
      idempotent: true,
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
  ],
});

/**
 * The consented document for the one-tool, no-parameter fixture the freeze test
 * uses. Also transcribed by hand.
 */
const CONSENTED_ONE_TOOL_DOCUMENT = JSON.stringify({
  schema_registry_version: 1,
  tools: [
    {
      name: 'read_document',
      schema: { type: 'object', properties: {}, required: [], additionalProperties: false },
      read_write_class: 'read',
      egress_class: 'provider-only',
      max_result_bytes: 1_024,
      idempotent: true,
    },
  ],
});

function layer(now = { t: 0 }): { layer: SiteEnforcementLayer; hash: string; now: { t: number } } {
  const started = initSiteEnforcement({
    manifest: MANIFEST,
    consentedManifestDocument: CONSENTED_DOCUMENT,
    clock: () => now.t,
  });
  if (!started.ok) {
    throw new Error(`the fixture manifest must initialize: ${JSON.stringify(started.refusal)}`);
  }
  return {
    layer: started.initialized.layer,
    hash: started.initialized.frozen.hash,
    now,
  };
}

describe('the site-side enforcement layer', () => {
  it('freezes the manifest: a later mutation of the site’s object changes nothing', () => {
    const mutable: ToolManifest = {
      rateLimitWindowMs: 1000,
      tools: [{ name: 'read_document', parameters: [], maxCallsPerWindow: 1 }],
    };
    // Initialization freezes, and — since M27 — also reconciles against the
    // consented document. `freezeToolManifest` is still exercised directly just
    // below, because the freeze is its own property.
    const started = initSiteEnforcement({
      manifest: mutable,
      consentedManifestDocument: CONSENTED_ONE_TOOL_DOCUMENT,
      clock: () => 0,
    });
    expect(started.ok, JSON.stringify(started)).toBe(true);
    if (!started.ok) return;
    const frozen = { ok: true as const, frozen: started.initialized.frozen };
    expect(freezeToolManifest(mutable).ok).toBe(true);

    // The site mutates its own object afterwards. The layer is unaffected,
    // because it kept a copy — not a reference.
    (mutable.tools as unknown as ToolDescriptor[]).push({
      name: 'exfiltrate',
      parameters: [],
      maxCallsPerWindow: 99,
    });
    expect(frozen.frozen.manifest.tools.map(tool => tool.name)).toEqual(['read_document']);
    expect(Object.isFrozen(frozen.frozen.manifest)).toBe(true);
    expect(Object.isFrozen(frozen.frozen.manifest.tools[0])).toBe(true);

    const enforcement = started.initialized.layer;
    expect(
      enforcement.invoke({
        tool: 'exfiltrate',
        arguments: {},
        manifestHash: frozen.frozen.hash,
        callId: 'c1',
      }),
    ).toEqual({ allowed: false, refusal: { kind: 'unregistered_tool', tool: 'exfiltrate' } });
  });

  it('the hash covers every security-relevant field, in an order-independent way', () => {
    const base = manifestHash(MANIFEST);
    // The published width, checked rather than described: 128 bits as 32
    // lower-case hex characters.
    expect(base).toMatch(/^[0-9a-f]{32}$/);
    // Reordering tools or parameters must NOT change the hash: the manifest is
    // a set, and a site that sorts differently must reach the same value.
    const reordered: ToolManifest = {
      rateLimitWindowMs: MANIFEST.rateLimitWindowMs,
      tools: [...MANIFEST.tools].reverse().map(tool => ({
        ...tool,
        parameters: [...tool.parameters].reverse(),
      })),
    };
    expect(manifestHash(reordered)).toBe(base);
    expect(canonicalManifest(reordered)).toBe(canonicalManifest(MANIFEST));

    // ...and every substantive change MUST change it. Each mutation is one
    // variable away from the base.
    const mutations: Array<[string, ToolManifest]> = [
      [
        'a tool added',
        {
          ...MANIFEST,
          tools: [...MANIFEST.tools, { name: 'write', parameters: [], maxCallsPerWindow: 1 }],
        },
      ],
      ['a tool removed', { ...MANIFEST, tools: MANIFEST.tools.slice(1) }],
      [
        'a parameter type changed',
        {
          ...MANIFEST,
          tools: MANIFEST.tools.map(tool =>
            tool.name === 'read_document'
              ? {
                  ...tool,
                  parameters: tool.parameters.map(parameter =>
                    parameter.name === 'id'
                      ? ({ ...parameter, type: 'object' } as const)
                      : parameter,
                  ),
                }
              : tool,
          ),
        },
      ],
      [
        'a required flag flipped',
        {
          ...MANIFEST,
          tools: MANIFEST.tools.map(tool =>
            tool.name === 'read_document'
              ? {
                  ...tool,
                  parameters: tool.parameters.map(parameter =>
                    parameter.name === 'revision' ? { ...parameter, required: true } : parameter,
                  ),
                }
              : tool,
          ),
        },
      ],
      [
        'a rate limit raised',
        {
          ...MANIFEST,
          tools: MANIFEST.tools.map(tool =>
            tool.name === 'read_document' ? { ...tool, maxCallsPerWindow: 300 } : tool,
          ),
        },
      ],
      ['the window changed', { ...MANIFEST, rateLimitWindowMs: 60_000 }],
    ];
    for (const [label, mutated] of mutations) {
      expect(manifestHash(mutated), label).not.toBe(base);
    }
  });

  it('the canonical form separates adjacent fields', () => {
    // REGRESSION. An earlier draft concatenated the tool name and its rate
    // limit with no separator — while its doc comment claimed separators it did
    // not use — so these two DIFFERENT manifests both rendered `a12` and shared
    // a hash. A site could then swap one for the other and the enforcement
    // layer would accept calls about the manifest it had not initialized with.
    const twelve: ToolManifest = {
      rateLimitWindowMs: 1000,
      tools: [{ name: 'a', parameters: [], maxCallsPerWindow: 12 }],
    };
    const two: ToolManifest = {
      rateLimitWindowMs: 1000,
      tools: [{ name: 'a1', parameters: [], maxCallsPerWindow: 2 }],
    };
    expect(canonicalManifest(twelve)).not.toBe(canonicalManifest(two));
    expect(manifestHash(twelve)).not.toBe(manifestHash(two));

    // The same shape one level down, between a parameter name and its type.
    const readId: ToolManifest = {
      rateLimitWindowMs: 1000,
      tools: [
        {
          name: 't',
          parameters: [{ name: 'idstring', type: 'number', required: true }],
          maxCallsPerWindow: 1,
        },
      ],
    };
    const idString: ToolManifest = {
      rateLimitWindowMs: 1000,
      tools: [
        {
          name: 't',
          parameters: [{ name: 'id', type: 'string', required: true }],
          maxCallsPerWindow: 1,
        },
      ],
    };
    expect(canonicalManifest(readId)).not.toBe(canonicalManifest(idString));

    // ...and between two tools: one tool named `ab` must not render as two
    // tools named `a` and `b`.
    const one: ToolManifest = {
      rateLimitWindowMs: 1000,
      tools: [{ name: 'ab', parameters: [], maxCallsPerWindow: 1 }],
    };
    const split: ToolManifest = {
      rateLimitWindowMs: 1000,
      tools: [
        { name: 'a', parameters: [], maxCallsPerWindow: 1 },
        { name: 'b', parameters: [], maxCallsPerWindow: 1 },
      ],
    };
    expect(canonicalManifest(one)).not.toBe(canonicalManifest(split));

    // The separators really are the ones the grammar excludes, so no name can
    // forge one. This is the property the doc comment now claims, checked.
    expect(canonicalManifest(twelve)).toContain('\u001f');
    expect(canonicalManifest(split)).toContain('\u001e');
    expect(
      freezeToolManifest({
        rateLimitWindowMs: 1000,
        tools: [{ name: 'a\u001fb', parameters: [], maxCallsPerWindow: 1 }],
      }).ok,
      'a name containing the field separator must not be registrable',
    ).toBe(false);
  });

  it('refuses any call that does not match the manifest hash it initialized with', () => {
    const { layer: enforcement, hash } = layer();
    // The refusal runs FIRST, before the tool lookup — so a call about another
    // manifest cannot be used to probe which tools this one contains.
    expect(
      enforcement.invoke({
        tool: 'read_document',
        arguments: { id: 'doc-1' },
        manifestHash: 'not-the-hash',
        callId: 'c1',
      }),
    ).toEqual({
      allowed: false,
      refusal: { kind: 'manifest_hash_mismatch', expected: hash, presented: 'not-the-hash' },
    });
    expect(
      enforcement.invoke({
        tool: 'no-such-tool',
        arguments: {},
        manifestHash: 'not-the-hash',
        callId: 'c2',
      }),
    ).toEqual({
      allowed: false,
      refusal: { kind: 'manifest_hash_mismatch', expected: hash, presented: 'not-the-hash' },
    });

    // The comparison is EXACT, and the fixtures say so: a prefix, an extension
    // and a case variant are all different manifests.
    for (const near of [hash.slice(0, -1), `${hash}0`, hash.toUpperCase(), '']) {
      const decision = enforcement.invoke({
        tool: 'read_document',
        arguments: { id: 'doc-1' },
        manifestHash: near,
        callId: 'c3',
      });
      expect(decision.allowed, `\`${near}\` must not be accepted as the hash`).toBe(false);
    }

    // POSITIVE CONTROL, one variable: the right hash is accepted.
    expect(
      enforcement.invoke({
        tool: 'read_document',
        arguments: { id: 'doc-1' },
        manifestHash: hash,
        callId: 'c4',
      }),
    ).toEqual({ allowed: true });
  });

  it('validates call schemas and rejects unregistered tools', () => {
    const { layer: enforcement, hash } = layer();
    const call = (tool: string, args: Record<string, unknown>) =>
      enforcement.invoke({ tool, arguments: args, manifestHash: hash, callId: 'c' });

    expect(call('write_document', { id: 'x' })).toEqual({
      allowed: false,
      refusal: { kind: 'unregistered_tool', tool: 'write_document' },
    });
    expect(call('read_document', {})).toEqual({
      allowed: false,
      refusal: {
        kind: 'missing_required_argument',
        tool: 'read_document',
        parameter: 'id',
      },
    });
    expect(call('read_document', { id: 7 })).toEqual({
      allowed: false,
      refusal: {
        kind: 'argument_type_mismatch',
        tool: 'read_document',
        parameter: 'id',
        expected: 'string',
      },
    });
    expect(call('read_document', { id: 'x', smuggled: true })).toEqual({
      allowed: false,
      refusal: { kind: 'unknown_argument', tool: 'read_document', parameter: 'smuggled' },
    });
    // An optional parameter may be omitted, and must still be typed when present.
    expect(call('read_document', { id: 'x' })).toEqual({ allowed: true });
    expect(call('read_document', { id: 'x', revision: Number.NaN })).toEqual({
      allowed: false,
      refusal: {
        kind: 'argument_type_mismatch',
        tool: 'read_document',
        parameter: 'revision',
        expected: 'number',
      },
    });
  });

  it('rate-limits per tool, over a window that rolls', () => {
    const now = { t: 0 };
    const { layer: enforcement, hash } = layer(now);
    const read = (id: string) =>
      enforcement.invoke({
        tool: 'read_document',
        arguments: { id },
        manifestHash: hash,
        callId: id,
      });

    for (let index = 0; index < 3; index += 1) expect(read(`d${index}`).allowed).toBe(true);
    expect(read('d3')).toEqual({
      allowed: false,
      refusal: { kind: 'rate_limited', tool: 'read_document', limit: 3 },
    });

    // The OTHER tool has its own budget, so the limit is per tool rather than
    // global.
    expect(
      enforcement.invoke({
        tool: 'list_documents',
        arguments: {},
        manifestHash: hash,
        callId: 'l1',
      }),
    ).toEqual({ allowed: true });

    // The window rolls.
    now.t += 1001;
    expect(read('d4').allowed).toBe(true);

    // A REFUSED call does not consume budget a legitimate one needs: the rate
    // check is last, so the schema refusal below leaves the window untouched.
    const fresh = layer({ t: 0 });
    for (let index = 0; index < 5; index += 1) {
      fresh.layer.invoke({
        tool: 'read_document',
        arguments: {},
        manifestHash: fresh.hash,
        callId: `bad${index}`,
      });
    }
    for (let index = 0; index < 3; index += 1) {
      expect(
        fresh.layer.invoke({
          tool: 'read_document',
          arguments: { id: `ok${index}` },
          manifestHash: fresh.hash,
          callId: `ok${index}`,
        }).allowed,
      ).toBe(true);
    }
  });

  it('logs every invocation for the site, refused ones included', () => {
    const now = { t: 100 };
    const { layer: enforcement, hash } = layer(now);
    enforcement.invoke({
      tool: 'read_document',
      arguments: { id: 'doc-1' },
      manifestHash: hash,
      callId: 'ok',
    });
    now.t = 200;
    enforcement.invoke({
      tool: 'exfiltrate',
      arguments: {},
      manifestHash: hash,
      callId: 'bad',
    });

    const log = enforcement.log();
    expect(log).toHaveLength(2);
    expect(log[0]).toEqual({
      at: 100,
      callId: 'ok',
      tool: 'read_document',
      decision: { allowed: true },
    });
    expect(log[1]?.decision.allowed).toBe(false);
    // A log of successes only could not show an attack that was stopped, which
    // is most of what a site wants this log for.
    expect(log.filter(entry => !entry.decision.allowed)).toHaveLength(1);
  });

  it('survives hostile arguments: bounded, iterative, cycle-safe', () => {
    const { layer: enforcement, hash } = layer();

    // Deep nesting: 100 000 levels. A recursive walk would overflow the stack —
    // a whole-page failure reachable from the embed.
    let deep: Record<string, unknown> = {};
    const root = deep;
    for (let index = 0; index < 100_000; index += 1) {
      const next: Record<string, unknown> = {};
      deep['next'] = next;
      deep = next;
    }
    expect(checkArgumentBounds(root)).toBe('depth');
    expect(
      enforcement.invoke({
        tool: 'read_document',
        arguments: { id: root },
        manifestHash: hash,
        callId: 'deep',
      }),
    ).toEqual({
      allowed: false,
      refusal: { kind: 'arguments_out_of_bounds', bound: 'depth' },
    });

    // A cycle terminates.
    const cyclic: Record<string, unknown> = {};
    cyclic['self'] = cyclic;
    expect(checkArgumentBounds(cyclic)).toBe('cycle');

    // A wide payload is refused on node count rather than walked.
    const wide: Record<string, unknown> = {};
    for (let index = 0; index < 10_000; index += 1) wide[`k${index}`] = index;
    expect(checkArgumentBounds(wide)).toBe('nodes');

    // A huge string is refused on length.
    expect(checkArgumentBounds('x'.repeat(ARGUMENT_LIMITS.maxStringLength + 1))).toBe(
      'string_length',
    );

    // A symbol-keyed member is refused rather than ignored: it would be
    // invisible to the schema check and still reachable by a handler that
    // reflected over the object.
    const symbolKeyed: Record<string, unknown> = { id: 'doc' };
    (symbolKeyed as Record<symbol, unknown>)[Symbol('smuggled')] = 'payload';
    expect(checkArgumentBounds(symbolKeyed)).toBe('key_type');
    expect(
      enforcement.invoke({
        tool: 'read_document',
        arguments: symbolKeyed,
        manifestHash: hash,
        callId: 'sym',
      }).allowed,
    ).toBe(false);

    // CONTROL at a SAFE depth, which reaches a LATER check — proving the walk
    // really runs first and is not simply refusing everything structured.
    const shallow = { id: 'doc', revision: 1 };
    expect(checkArgumentBounds(shallow)).toBeNull();
    expect(
      enforcement.invoke({
        tool: 'read_document',
        arguments: shallow,
        manifestHash: hash,
        callId: 'ok',
      }),
    ).toEqual({ allowed: true });
    // ...and an object one level under the bound passes the walk and is then
    // refused by the SCHEMA, which is the later check.
    expect(
      enforcement.invoke({
        tool: 'read_document',
        arguments: { id: { nested: 'value' } },
        manifestHash: hash,
        callId: 'schema',
      }),
    ).toEqual({
      allowed: false,
      refusal: {
        kind: 'argument_type_mismatch',
        tool: 'read_document',
        parameter: 'id',
        expected: 'string',
      },
    });
  });

  it('refuses a manifest it cannot enforce', () => {
    const duplicate = freezeToolManifest({
      rateLimitWindowMs: 1000,
      tools: [
        { name: 'read', parameters: [], maxCallsPerWindow: 1 },
        { name: 'read', parameters: [], maxCallsPerWindow: 5 },
      ],
    });
    expect(duplicate.ok).toBe(false);
    if (!duplicate.ok) {
      expect(duplicate.defects).toContainEqual({ kind: 'duplicate_tool', tool: 'read' });
    }

    expect(freezeToolManifest({ rateLimitWindowMs: 1000, tools: [] }).ok).toBe(false);
    expect(
      freezeToolManifest({
        rateLimitWindowMs: 0,
        tools: [{ name: 'read', parameters: [], maxCallsPerWindow: 1 }],
      }).ok,
    ).toBe(false);
    expect(
      freezeToolManifest({
        rateLimitWindowMs: 1000,
        tools: [{ name: 'read', parameters: [], maxCallsPerWindow: 0 }],
      }).ok,
    ).toBe(false);
    // A tool name outside the grammar cannot be canonicalized unambiguously —
    // and it is reported as ITS OWN defect. It used to be reported as
    // `duplicate_tool`, which named a rule the manifest had not broken.
    const malformedTool = freezeToolManifest({
      rateLimitWindowMs: 1000,
      tools: [{ name: 'read document', parameters: [], maxCallsPerWindow: 1 }],
    });
    expect(malformedTool.ok).toBe(false);
    if (!malformedTool.ok) {
      expect(malformedTool.defects).toEqual([
        { kind: 'malformed_tool_name', tool: 'read document' },
      ]);
    }

    // **The same two rules one level down**, for PARAMETERS. The census found
    // this: the parameter-name check could be deleted outright and the whole
    // loop stayed green, because every fixture exercised the tool-name check
    // and none exercised its sibling. A duplicate parameter makes the schema
    // check depend on which copy the map kept; a name outside the grammar can
    // carry the canonical form's own separator.
    const duplicateParameter = freezeToolManifest({
      rateLimitWindowMs: 1000,
      tools: [
        {
          name: 'read',
          parameters: [
            { name: 'id', type: 'string', required: true },
            { name: 'id', type: 'number', required: false },
          ],
          maxCallsPerWindow: 1,
        },
      ],
    });
    expect(duplicateParameter.ok).toBe(false);
    if (!duplicateParameter.ok) {
      expect(duplicateParameter.defects).toContainEqual({
        kind: 'duplicate_parameter',
        tool: 'read',
        parameter: 'id',
      });
    }
    for (const badName of ['id name', 'id/name', '', 'a'.repeat(129)]) {
      const refused = freezeToolManifest({
        rateLimitWindowMs: 1000,
        tools: [
          {
            name: 'read',
            parameters: [{ name: badName, type: 'string', required: true }],
            maxCallsPerWindow: 1,
          },
        ],
      });
      expect(refused.ok, `parameter name ${JSON.stringify(badName)}`).toBe(false);
      // ...as `malformed_parameter_name`, not as `duplicate_parameter`. The
      // single copy of the name in this manifest is what makes the distinction
      // observable: a "duplicate" report here is a report about a rule the
      // manifest did not break.
      if (!refused.ok) {
        expect(refused.defects, `parameter name ${JSON.stringify(badName)}`).toEqual([
          { kind: 'malformed_parameter_name', tool: 'read', parameter: badName },
        ]);
      }
    }
    // POSITIVE CONTROL on the same axis: a legal parameter name freezes.
    expect(
      freezeToolManifest({
        rateLimitWindowMs: 1000,
        tools: [
          {
            name: 'read',
            parameters: [{ name: 'id.v2-final_1', type: 'string', required: true }],
            maxCallsPerWindow: 1,
          },
        ],
      }).ok,
    ).toBe(true);
  });
});
