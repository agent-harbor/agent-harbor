/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * **The site-side enforcement layer must freeze the same effective manifest the
 * consent screen displayed** (TPWI M14; M13 residual 3).
 *
 * # The residual, in M13's own words
 *
 * > `@agent-harbor/embed`'s `manifestHash` is a deliberately non-cryptographic
 * > digest over a canonical serialization: the layer compares a value it computed
 * > against a value it computed. […] It is the site's integrity check on its
 * > **own** initialization and is **not** `tool_manifest_hash`. […] the site-side
 * > layer is a **fourth** component that must agree with it, because a site whose
 * > enforcement layer freezes a different effective manifest than the one consent
 * > displayed is the same confused deputy from the other end.
 *
 * So what must agree is not the two *hashes* — one is cryptographic and
 * server-computed, the other is a site-local FNV fold, and forcing them together
 * would mean either making the site's layer async (unavailable on an insecure
 * origin during development, which is exactly why M13 chose FNV) or weakening
 * `tool_manifest_hash`. What must agree is the **effective manifest**: the tool
 * set, each tool's parameters, each parameter's type, and which parameters are
 * required.
 *
 * {@link manifestAgreementDefects} is that comparison. It is implemented once and
 * it lives here rather than in `@agent-harbor/embed` because it is knowledge both
 * parties to the protocol need — the same reason the `postMessage` schema lives
 * here — and because this package is where the shared canonicalizing parser is.
 *
 * # The types are structural on purpose
 *
 * {@link SiteToolDescriptor} and {@link SiteToolParameter} are *structurally*
 * identical to `@agent-harbor/embed`'s `ToolDescriptor` and `ToolParameter`, so a
 * site passes `frozen.manifest.tools` straight in and TypeScript accepts it —
 * with no package dependency edge in either direction. A nominal type would have
 * required one, and a dependency edge from `embed` to `embed-protocol` needs a
 * build-order change this milestone is not making.
 */

import {
  isRefusal as isManifestRefusal,
  parseToolManifest,
  type ParsedManifest,
} from './manifest.js';

/** The primitive types a site's enforcement layer can express for a parameter. */
export type SiteParameterType = 'string' | 'number' | 'boolean' | 'object' | 'array';

/** One parameter of a tool the site registered. */
export interface SiteToolParameter {
  readonly name: string;
  readonly type: SiteParameterType;
  readonly required: boolean;
}

/** One tool the site registered. */
export interface SiteToolDescriptor {
  readonly name: string;
  readonly parameters: readonly SiteToolParameter[];
}

/**
 * Why a site's frozen manifest does not agree with the consented one.
 *
 * Two directions per axis, because a one-sided comparison misses half the cases:
 * a tool the site enforces and consent never showed is as wrong as a tool consent
 * showed and the site does not enforce.
 */
export type ManifestAgreementDefect =
  | { readonly kind: 'tool_not_consented'; readonly tool: string }
  | { readonly kind: 'consented_tool_not_enforced'; readonly tool: string }
  | { readonly kind: 'parameter_not_consented'; readonly tool: string; readonly parameter: string }
  | {
      readonly kind: 'consented_parameter_not_enforced';
      readonly tool: string;
      readonly parameter: string;
    }
  | {
      readonly kind: 'required_flag_disagrees';
      readonly tool: string;
      readonly parameter: string;
      readonly consented: boolean;
      readonly enforced: boolean;
    }
  | {
      readonly kind: 'type_disagrees';
      readonly tool: string;
      readonly parameter: string;
      readonly consented: string;
      readonly enforced: string;
    }
  | { readonly kind: 'consented_manifest_unreadable'; readonly detail: string };

/**
 * The parameter type each schema `type` corresponds to.
 *
 * Total over the platform's closed schema-type set, minus `null`: a parameter
 * whose only permitted value is `null` is not a parameter, and mapping it to
 * something would mean this comparison silently accepted a constraint the site's
 * layer cannot express. Its absence makes that a refusal instead.
 *
 * `integer` maps to `number` because the site's model has no integer type and the
 * manifest grammar has no float — over the manifest grammar the two name the same
 * set of values.
 */
const SCHEMA_TYPE_TO_PARAMETER_TYPE: Readonly<Record<string, SiteParameterType>> = Object.freeze({
  array: 'array',
  boolean: 'boolean',
  integer: 'number',
  object: 'object',
  string: 'string',
});

/** The effective manifest a consented document declares. */
export interface ConsentedManifestView {
  /** The tool set, in canonical (name) order. */
  readonly tools: readonly SiteToolDescriptor[];
  /** The canonical bytes `tool_manifest_hash` is taken over. */
  readonly canonicalJson: string;
}

/**
 * Read the consented manifest document into the site's model.
 *
 * Goes through {@link parseToolManifest} — the shared canonicalizing parser — so
 * the effective manifest compared against is the one the grammar defines rather
 * than one this file re-derived. Re-deriving it here would be the extra
 * canonicalization the whole contract exists to prevent.
 */
export function readConsentedManifest(
  documentText: string,
): { ok: true; view: ConsentedManifestView } | { ok: false; defects: ManifestAgreementDefect[] } {
  const parsed = parseToolManifest(documentText);
  if (isManifestRefusal(parsed)) {
    return {
      ok: false,
      defects: [{ kind: 'consented_manifest_unreadable', detail: parsed.detail }],
    };
  }
  return viewOf(parsed);
}

function viewOf(
  parsed: ParsedManifest,
): { ok: true; view: ConsentedManifestView } | { ok: false; defects: ManifestAgreementDefect[] } {
  const defects: ManifestAgreementDefect[] = [];
  const tools: SiteToolDescriptor[] = [];
  for (const tool of parsed.tools) {
    // The stored schema text came out of the canonical encoder, so it parses.
    // A `catch` here would be an arm no input reaches; the grammar refused
    // anything unparseable upstream.
    const schema = JSON.parse(tool.schemaJson) as {
      properties?: Record<string, { type?: string }>;
      required?: readonly string[];
    };
    const required = new Set(schema.required ?? []);
    const parameters: SiteToolParameter[] = [];
    // `Object.entries` order is insertion order, and the canonical encoder
    // emitted the keys sorted, so the parameter order here is canonical too —
    // which matters because the comparison below reports the first disagreement
    // and a nondeterministic order would make the report nondeterministic.
    for (const [name, declared] of Object.entries(schema.properties ?? {})) {
      const mapped = SCHEMA_TYPE_TO_PARAMETER_TYPE[declared.type ?? ''];
      if (mapped === undefined) {
        defects.push({
          kind: 'consented_manifest_unreadable',
          detail: `tool \`${tool.name}\` parameter \`${name}\` declares the type \`${
            declared.type ?? '(absent)'
          }\`, which a site-side enforcement layer cannot express`,
        });
        continue;
      }
      parameters.push({ name, type: mapped, required: required.has(name) });
    }
    tools.push({ name: tool.name, parameters });
  }
  if (defects.length > 0) {
    return { ok: false, defects };
  }
  return { ok: true, view: { tools, canonicalJson: parsed.canonicalJson } };
}

/**
 * Every way the site's frozen tool set and the consented one disagree.
 *
 * Empty means they agree. **Not** a boolean: a site has to be able to see *which*
 * tool or parameter parted, because the failure mode is a divergence nobody
 * noticed.
 */
export function manifestAgreementDefects(
  enforced: readonly SiteToolDescriptor[],
  consented: ConsentedManifestView,
): ManifestAgreementDefect[] {
  const defects: ManifestAgreementDefect[] = [];
  const consentedTools = new Map(consented.tools.map(tool => [tool.name, tool]));
  const enforcedTools = new Map(enforced.map(tool => [tool.name, tool]));

  for (const name of enforcedTools.keys()) {
    if (!consentedTools.has(name)) {
      defects.push({ kind: 'tool_not_consented', tool: name });
    }
  }
  for (const name of consentedTools.keys()) {
    if (!enforcedTools.has(name)) {
      defects.push({ kind: 'consented_tool_not_enforced', tool: name });
    }
  }
  for (const [name, enforcedTool] of enforcedTools) {
    const consentedTool = consentedTools.get(name);
    if (consentedTool === undefined) {
      continue;
    }
    const consentedParameters = new Map(consentedTool.parameters.map(p => [p.name, p]));
    const enforcedParameters = new Map(enforcedTool.parameters.map(p => [p.name, p]));
    for (const parameter of enforcedParameters.keys()) {
      if (!consentedParameters.has(parameter)) {
        defects.push({ kind: 'parameter_not_consented', tool: name, parameter });
      }
    }
    for (const parameter of consentedParameters.keys()) {
      if (!enforcedParameters.has(parameter)) {
        defects.push({ kind: 'consented_parameter_not_enforced', tool: name, parameter });
      }
    }
    for (const [parameter, enforcedParameter] of enforcedParameters) {
      const consentedParameter = consentedParameters.get(parameter);
      if (consentedParameter === undefined) {
        continue;
      }
      if (consentedParameter.required !== enforcedParameter.required) {
        defects.push({
          kind: 'required_flag_disagrees',
          tool: name,
          parameter,
          consented: consentedParameter.required,
          enforced: enforcedParameter.required,
        });
      }
      if (consentedParameter.type !== enforcedParameter.type) {
        defects.push({
          kind: 'type_disagrees',
          tool: name,
          parameter,
          consented: consentedParameter.type,
          enforced: enforcedParameter.type,
        });
      }
    }
  }
  return defects;
}

/**
 * Every defect kind {@link manifestAgreementDefects} and
 * {@link readConsentedManifest} can produce.
 *
 * Enumerated so the verification sweep can require a fixture per kind rather
 * than asserting that "some defect" was reported —
 * `assert(defects.length > 0)` passes equally well against a comparison that
 * reports everything.
 */
export const AGREEMENT_DEFECT_KINDS: readonly ManifestAgreementDefect['kind'][] = Object.freeze([
  'consented_manifest_unreadable',
  'consented_parameter_not_enforced',
  'consented_tool_not_enforced',
  'parameter_not_consented',
  'required_flag_disagrees',
  'tool_not_consented',
  'type_disagrees',
]);
