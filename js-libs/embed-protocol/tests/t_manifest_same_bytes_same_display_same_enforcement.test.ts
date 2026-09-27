/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TPWI **M14** verification:
 * `t_manifest_same_bytes_same_display_same_enforcement` — the site-side half.
 * (M13 residual 3.)
 *
 * # What must agree, and what deliberately must not
 *
 * The site-side enforcement layer in `@agent-harbor/embed` computes its own
 * **non-cryptographic** `manifestHash`: an FNV fold over its own canonical
 * serialization. M13 chose that on stated grounds — requiring `crypto.subtle`
 * would make the layer async and unavailable on an insecure origin during local
 * development — and recorded that it is the site's integrity check on its own
 * initialization, **not** `tool_manifest_hash`.
 *
 * So this test does not compare the two hashes; comparing them would be wrong.
 * What it compares is the **effective manifest**: the tool set, each tool's
 * parameters, each parameter's type, and which parameters are required. A site
 * whose layer freezes a different effective manifest than the one consent
 * displayed is the same confused deputy from the other end, and that is exactly
 * what `manifestAgreementDefects` refuses.
 *
 * # Why the enforced side is transcribed by hand here
 *
 * `readConsentedManifest` derives the consented view from the document. If the
 * enforced side were derived the same way, this test would compare a function to
 * itself — the tautology that let M6 ship a JWS with no protected header. So the
 * enforced side below is a **hand transcription** of what the document declares,
 * written out as a site would write it, and the agreement assertion is between
 * that transcription and the parser's derivation.
 */

import { describe, expect, it } from 'vitest';

import {
  AGREEMENT_DEFECT_KINDS,
  manifestAgreementDefects,
  readConsentedManifest,
  type ManifestAgreementDefect,
  type SiteToolDescriptor,
} from '../src/manifest-agreement.js';

/**
 * The consented document: two tools, one read and one write, with three
 * parameters between them and one of each requiredness.
 */
const CONSENTED_DOCUMENT = JSON.stringify({
  schema_registry_version: 1,
  tools: [
    {
      name: 'read_document',
      schema: {
        type: 'object',
        properties: {
          id: { type: 'string' },
          revision: { type: 'integer' },
        },
        required: ['id'],
        additionalProperties: false,
      },
      read_write_class: 'read',
      egress_class: 'provider-only',
      max_result_bytes: 65_536,
      idempotent: true,
    },
    {
      name: 'append_comment',
      schema: {
        type: 'object',
        properties: {
          body: { type: 'string' },
        },
        required: ['body'],
        additionalProperties: false,
      },
      read_write_class: 'write',
      egress_class: 'site-writeback',
      max_result_bytes: 4_096,
      idempotent: false,
    },
  ],
});

/**
 * The same manifest, as a site's own enforcement layer declares it — transcribed
 * by hand from the document above rather than derived from it.
 *
 * Note the tool order: `append_comment` before `read_document`, because the
 * canonical form sorts by name and a site that listed them in its own order must
 * still agree. An implementation comparing arrays positionally would pass every
 * other case here and fail this one.
 */
function siteDeclaredTools(): SiteToolDescriptor[] {
  return [
    {
      name: 'append_comment',
      parameters: [{ name: 'body', type: 'string', required: true }],
    },
    {
      name: 'read_document',
      parameters: [
        { name: 'id', type: 'string', required: true },
        { name: 'revision', type: 'number', required: false },
      ],
    },
  ];
}

describe('t_manifest_same_bytes_same_display_same_enforcement', () => {
  it('the consented document reads into the effective manifest a site would declare', () => {
    const result = readConsentedManifest(CONSENTED_DOCUMENT);
    expect(result.ok, JSON.stringify(result)).toBe(true);
    if (!result.ok) {
      return;
    }
    // Same bytes -> same DISPLAYED manifest: the tool set, in canonical order,
    // is what a consent screen renders.
    expect(result.view.tools.map(tool => tool.name)).toEqual(['append_comment', 'read_document']);
    // Same bytes -> same ENFORCED manifest: the site's own transcription agrees,
    // with no defects at all.
    expect(manifestAgreementDefects(siteDeclaredTools(), result.view)).toEqual([]);
    // And the canonical bytes are what `tool_manifest_hash` is taken over, so a
    // site can log the exact value the grant is frozen to.
    expect(result.view.canonicalJson.startsWith('{"schema_registry_version":1,"tools":[')).toBe(
      true,
    );
    // `integer` became `number`: the site's model has no integer type, and the
    // manifest grammar has no float, so the two name the same set of values.
    const revision = result.view.tools
      .find(tool => tool.name === 'read_document')
      ?.parameters.find(parameter => parameter.name === 'revision');
    expect(revision).toEqual({ name: 'revision', type: 'number', required: false });
  });

  /**
   * Every way the two can part, with a fixture per defect kind and exactly one
   * variable changed from the agreeing case.
   *
   * `expect(defects).toEqual([])` in the positive control above passes equally
   * well against a comparison that reports nothing, so the table below is what
   * makes it mean something — and the sweep is driven from
   * {@link AGREEMENT_DEFECT_KINDS} so a kind added later has no default.
   */
  it('refuses every way a site’s layer can diverge from what consent displayed', () => {
    const consented = readConsentedManifest(CONSENTED_DOCUMENT);
    expect(consented.ok).toBe(true);
    if (!consented.ok) {
      return;
    }

    const cases: [ManifestAgreementDefect['kind'], () => ManifestAgreementDefect[]][] = [
      [
        'tool_not_consented',
        () => {
          const tools = siteDeclaredTools();
          tools.push({ name: 'delete_everything', parameters: [] });
          return manifestAgreementDefects(tools, consented.view);
        },
      ],
      [
        'consented_tool_not_enforced',
        () =>
          manifestAgreementDefects(
            siteDeclaredTools().filter(tool => tool.name !== 'append_comment'),
            consented.view,
          ),
      ],
      [
        'parameter_not_consented',
        () =>
          manifestAgreementDefects(
            siteDeclaredTools().map(tool =>
              tool.name === 'append_comment'
                ? {
                    ...tool,
                    parameters: [
                      ...tool.parameters,
                      { name: 'as_user', type: 'string' as const, required: false },
                    ],
                  }
                : tool,
            ),
            consented.view,
          ),
      ],
      [
        'consented_parameter_not_enforced',
        () =>
          manifestAgreementDefects(
            siteDeclaredTools().map(tool =>
              tool.name === 'read_document'
                ? {
                    ...tool,
                    parameters: tool.parameters.filter(p => p.name !== 'revision'),
                  }
                : tool,
            ),
            consented.view,
          ),
      ],
      [
        'required_flag_disagrees',
        () =>
          manifestAgreementDefects(
            siteDeclaredTools().map(tool =>
              tool.name === 'read_document'
                ? {
                    ...tool,
                    parameters: tool.parameters.map(p =>
                      p.name === 'revision' ? { ...p, required: true } : p,
                    ),
                  }
                : tool,
            ),
            consented.view,
          ),
      ],
      [
        'type_disagrees',
        () =>
          manifestAgreementDefects(
            siteDeclaredTools().map(tool =>
              tool.name === 'read_document'
                ? {
                    ...tool,
                    parameters: tool.parameters.map(p =>
                      p.name === 'id' ? { ...p, type: 'object' as const } : p,
                    ),
                  }
                : tool,
            ),
            consented.view,
          ),
      ],
      [
        'consented_manifest_unreadable',
        () => {
          // A refused document, and a document whose parameter type the site's
          // model cannot express: both must be refusals rather than partial
          // views, because a partial view is a manifest the site enforces less
          // of than consent displayed.
          const refused = readConsentedManifest('{"schema_registry_version":1}');
          expect(refused.ok).toBe(false);
          const nullTyped = readConsentedManifest(
            CONSENTED_DOCUMENT.replace('"type":"integer"', '"type":"null"'),
          );
          expect(nullTyped.ok).toBe(false);
          return refused.ok ? [] : refused.defects;
        },
      ],
    ];

    const covered = new Set<string>();
    for (const [kind, run] of cases) {
      const defects = run();
      expect(
        defects.map(defect => defect.kind),
        kind,
      ).toContain(kind);
      covered.add(kind);
    }
    expect([...covered].sort()).toEqual([...AGREEMENT_DEFECT_KINDS].sort());
  });

  /**
   * The site's own hash is deliberately **not** `tool_manifest_hash`, and this is
   * the assertion that keeps someone from "fixing" that.
   *
   * The canonical bytes are 32 hex characters longer than any FNV fold and are
   * not a hash at all — they are the serialization both sides agree on. Asserting
   * the shape here records the distinction M13 made on stated grounds, so a later
   * reader who tries to compare the two values finds out why that is wrong from a
   * failing test rather than from a comment.
   */
  it('does not conflate the site-local digest with tool_manifest_hash', () => {
    const consented = readConsentedManifest(CONSENTED_DOCUMENT);
    expect(consented.ok).toBe(true);
    if (!consented.ok) {
      return;
    }
    // The canonical form is a JSON document, not a digest. A site-local FNV fold
    // is 32 hex characters; `tool_manifest_hash` is 64. Neither is this.
    expect(consented.view.canonicalJson).toMatch(/^\{".*\}$/s);
    expect(consented.view.canonicalJson).not.toMatch(/^[0-9a-f]{32}$/);
    expect(consented.view.canonicalJson).not.toMatch(/^[0-9a-f]{64}$/);
    // And no member of the view is a hash: the agreement contract is over the
    // effective manifest, so there is nothing here for a caller to mistake for
    // one.
    expect(Object.keys(consented.view).sort()).toEqual(['canonicalJson', 'tools']);
  });
});
