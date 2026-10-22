/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The **site-side enforcement layer** (TPWI M13 deliverable 6; spec lines
 * 3114-3127).
 *
 * > an iframe is **not** SRI-pinnable the way a `<script>` SDK include is […]
 * > a compromised AH-served embed cannot read the DOM but **can drive the
 * > intentionally-exposed tool channel**. So "SRI/CID pinning" does **not**
 * > apply to the iframe […]. Instead, the site MUST run a **site-side,
 * > SRI-pinned SDK enforcement layer** that **freezes the tool manifest**,
 * > validates call schemas, **rejects unregistered tools**, rate-limits calls,
 * > logs tool invocations for the site, and refuses any tool call that does not
 * > match the manifest hash the site initialized.
 *
 * # Whose code this is, and why that is the whole point
 *
 * This runs in the **site's** page, from the **site's** pinned SDK bundle. It is
 * the site's last line against a compromised embed, so every decision it makes
 * is taken from state the site froze at `init` and never from anything that
 * arrives with a call. Concretely: the manifest is copied and deep-frozen at
 * `init`, the hash is computed over the frozen copy, and
 * {@link SiteEnforcementLayer.invoke} compares the hash a call carries against
 * **that** value — not against a hash the call supplies a manifest for.
 *
 * # The parser runs on hostile input
 *
 * Arguments arrive from the embed, so {@link checkArgumentBounds} is written to
 * the rules a parser on an attacker-controlled path needs: an explicit depth
 * bound walked **iteratively** (no recursion, so a 100 000-deep object is a
 * refusal rather than a stack overflow), a node-count bound, a string-length
 * bound, and a `Set`-based cycle check so a self-referential object terminates.
 * The walk runs **before** the schema check, so a hostile payload is refused
 * without being traversed twice.
 */

// A VALUE import, not `import type`: the constructor calls
// `ConsentAgreement.holds` at run time, because the parameter's type alone
// stops only TypeScript callers (M27 residual 3).
import { ConsentAgreement } from './consent-agreement.js';

/** The primitive types a tool parameter may declare. */
export type ToolParameterType = 'string' | 'number' | 'boolean' | 'object' | 'array';

/** One parameter of a registered tool. */
export interface ToolParameter {
  readonly name: string;
  readonly type: ToolParameterType;
  readonly required: boolean;
}

/** One tool the site registered. */
export interface ToolDescriptor {
  readonly name: string;
  readonly parameters: readonly ToolParameter[];
  /** Calls per {@link ToolManifest.rateLimitWindowMs}. */
  readonly maxCallsPerWindow: number;
}

/** The manifest the site declares and freezes. */
export interface ToolManifest {
  readonly tools: readonly ToolDescriptor[];
  /** The window every tool's rate limit is measured over. */
  readonly rateLimitWindowMs: number;
}

/** Why a manifest could not be frozen. */
export type ManifestDefect =
  | { readonly kind: 'duplicate_tool'; readonly tool: string }
  | { readonly kind: 'malformed_tool_name'; readonly tool: string }
  | { readonly kind: 'duplicate_parameter'; readonly tool: string; readonly parameter: string }
  | { readonly kind: 'malformed_parameter_name'; readonly tool: string; readonly parameter: string }
  | { readonly kind: 'no_tools' }
  | { readonly kind: 'non_positive_rate_limit'; readonly tool: string }
  | { readonly kind: 'non_positive_window' };

/** A manifest that has been validated, deep-frozen and hashed. */
export interface FrozenToolManifest {
  readonly manifest: ToolManifest;
  /** The canonical hash the site initialized with. */
  readonly hash: string;
}

/** Field separator: `US` (U+001F), which {@link NAME_GRAMMAR} excludes from every name. */
const FIELD = '\u001f';

/** Record separator: `RS` (U+001E), likewise excluded. */
const RECORD = '\u001e';

/**
 * The canonical serialization the manifest hash is computed over.
 *
 * Deterministic and order-independent: tools and parameters are sorted by name
 * and every field is emitted.
 *
 * The separators are {@link FIELD} and {@link RECORD}, which
 * {@link NAME_GRAMMAR} excludes from every tool and parameter name — so no value
 * can contain one, and no two distinct manifests can serialize to the same
 * string. That matters concretely: an earlier draft of this function
 * concatenated the tool name and its rate limit with **no** separator, while
 * documenting separators it did not use. A tool `a` with `maxCallsPerWindow: 12`
 * and a tool `a1` with `maxCallsPerWindow: 2` both rendered `a12` — two
 * different manifests with one hash, and a doc comment asserting the opposite.
 * The regression is `the canonical form separates adjacent fields`.
 *
 * Two manifests that differ in any security-relevant way — a tool added, a
 * parameter's type changed, a required flag flipped, a rate limit raised —
 * therefore produce different bytes.
 */
export function canonicalManifest(manifest: ToolManifest): string {
  const tools = [...manifest.tools].sort((left, right) => (left.name < right.name ? -1 : 1));
  const parts: string[] = [`window${FIELD}${manifest.rateLimitWindowMs}`];
  for (const tool of tools) {
    const parameters = [...tool.parameters].sort((left, right) =>
      left.name < right.name ? -1 : 1,
    );
    parts.push(
      [
        tool.name,
        String(tool.maxCallsPerWindow),
        ...parameters.map(parameter =>
          [parameter.name, parameter.type, parameter.required ? '1' : '0'].join(FIELD),
        ),
      ].join(FIELD),
    );
  }
  return parts.join(RECORD);
}

/**
 * A deterministic **128-bit** hash over the canonical manifest, rendered as 32
 * lower-case hex characters.
 *
 * Four 32-bit FNV-1a passes, each with a different initial basis and each
 * perturbing the input by its lane index, concatenated. It is deliberately **not** a
 * cryptographic hash: the site-side layer compares a value it computed itself
 * against a value it computed itself, so the property needed is *determinism and
 * collision resistance against accident*, not resistance to a chosen-prefix
 * attack — and requiring `crypto.subtle` here would make the enforcement layer
 * async and unavailable on insecure origins during local development. The
 * cryptographic `tool_manifest_hash` that is frozen into consent and re-checked
 * at the relay is the **platform's**, computed server-side (M14); this one is
 * the site's own integrity check on its own initialization.
 */
export function manifestHash(manifest: ToolManifest): string {
  const canonical = canonicalManifest(manifest);
  const lanes = [0x811c9dc5, 0x01000193, 0x9e3779b9, 0x85ebca6b];
  for (let lane = 0; lane < lanes.length; lane += 1) {
    let hash = lanes[lane] as number;
    for (let index = 0; index < canonical.length; index += 1) {
      hash ^= canonical.charCodeAt(index) + lane;
      hash = Math.imul(hash, 0x01000193) >>> 0;
    }
    lanes[lane] = hash >>> 0;
  }
  return lanes.map(lane => lane.toString(16).padStart(8, '0')).join('');
}

/** Tool and parameter names the layer will accept. */
const NAME_GRAMMAR = /^[A-Za-z0-9_.-]{1,128}$/;

/** Recursively freeze `value`, so a later mutation of the manifest is impossible. */
function deepFreeze<T>(value: T): T {
  if (value !== null && typeof value === 'object') {
    for (const member of Object.values(value as Record<string, unknown>)) deepFreeze(member);
    Object.freeze(value);
  }
  return value;
}

/**
 * Validate, deep-freeze and hash a manifest.
 *
 * Returns the defects rather than throwing on the first, so a site fixing its
 * manifest sees the whole list. The copy is **structural**: the site's own
 * object is not retained, so mutating it afterwards changes nothing the layer
 * enforces.
 */
export function freezeToolManifest(
  manifest: ToolManifest,
): { ok: true; frozen: FrozenToolManifest } | { ok: false; defects: ManifestDefect[] } {
  const defects: ManifestDefect[] = [];
  if (manifest.tools.length === 0) defects.push({ kind: 'no_tools' });
  if (manifest.rateLimitWindowMs <= 0) defects.push({ kind: 'non_positive_window' });

  const seenTools = new Set<string>();
  const tools: ToolDescriptor[] = [];
  for (const tool of manifest.tools) {
    // Two different defects, reported as two different kinds. They were one
    // `duplicate_tool` arm, which told a site with a name like `read document`
    // that it had declared the tool twice — a diagnostic pointing at the wrong
    // line, for the one audience (the integrating site) that has to act on it.
    if (!NAME_GRAMMAR.test(tool.name)) {
      defects.push({ kind: 'malformed_tool_name', tool: tool.name });
    } else if (seenTools.has(tool.name)) {
      defects.push({ kind: 'duplicate_tool', tool: tool.name });
    }
    seenTools.add(tool.name);
    if (tool.maxCallsPerWindow <= 0) {
      defects.push({ kind: 'non_positive_rate_limit', tool: tool.name });
    }
    const seenParameters = new Set<string>();
    const parameters: ToolParameter[] = [];
    for (const parameter of tool.parameters) {
      // The same two rules, one level down, reported as the same two kinds.
      if (!NAME_GRAMMAR.test(parameter.name)) {
        defects.push({
          kind: 'malformed_parameter_name',
          tool: tool.name,
          parameter: parameter.name,
        });
      } else if (seenParameters.has(parameter.name)) {
        defects.push({
          kind: 'duplicate_parameter',
          tool: tool.name,
          parameter: parameter.name,
        });
      }
      seenParameters.add(parameter.name);
      parameters.push({
        name: parameter.name,
        type: parameter.type,
        required: parameter.required,
      });
    }
    tools.push({ name: tool.name, parameters, maxCallsPerWindow: tool.maxCallsPerWindow });
  }

  if (defects.length > 0) return { ok: false, defects };
  const copy: ToolManifest = deepFreeze({
    tools,
    rateLimitWindowMs: manifest.rateLimitWindowMs,
  });
  return { ok: true, frozen: deepFreeze({ manifest: copy, hash: manifestHash(copy) }) };
}

/** A tool call arriving from the embed. */
export interface ToolCall {
  readonly tool: string;
  readonly arguments: Record<string, unknown>;
  /** The manifest hash the caller believes is in force. */
  readonly manifestHash: string;
  /** The caller's id for this invocation, for the site's own log. */
  readonly callId: string;
}

/** Why a call was refused. */
export type EnforcementRefusal =
  /** The call names a tool the site never registered. */
  | { readonly kind: 'unregistered_tool'; readonly tool: string }
  /**
   * The call's manifest hash is not the one this layer initialized with.
   *
   * The refusal the spec's "refuses any tool call that does not match the
   * manifest hash the site initialized" names, and the one a swapped or
   * re-negotiated manifest earns.
   */
  | {
      readonly kind: 'manifest_hash_mismatch';
      readonly expected: string;
      readonly presented: string;
    }
  | {
      readonly kind: 'missing_required_argument';
      readonly tool: string;
      readonly parameter: string;
    }
  | { readonly kind: 'unknown_argument'; readonly tool: string; readonly parameter: string }
  | {
      readonly kind: 'argument_type_mismatch';
      readonly tool: string;
      readonly parameter: string;
      readonly expected: ToolParameterType;
    }
  /** The arguments exceed a structural bound. */
  | { readonly kind: 'arguments_out_of_bounds'; readonly bound: ArgumentBound }
  | { readonly kind: 'rate_limited'; readonly tool: string; readonly limit: number };

/** A structural bound hostile arguments can breach. */
export type ArgumentBound = 'depth' | 'nodes' | 'string_length' | 'cycle' | 'key_type';

/** The layer's decision about one call. */
export type EnforcementDecision =
  | { readonly allowed: true }
  | { readonly allowed: false; readonly refusal: EnforcementRefusal };

/** One entry in the site's own invocation log. */
export interface InvocationRecord {
  readonly at: number;
  readonly callId: string;
  readonly tool: string;
  readonly decision: EnforcementDecision;
}

/** The structural bounds arguments are checked against, before anything else. */
export const ARGUMENT_LIMITS = {
  /** Deepest nesting accepted. */
  maxDepth: 16,
  /** Most nodes walked. */
  maxNodes: 4096,
  /** Longest string accepted, in UTF-16 code units. */
  maxStringLength: 64 * 1024,
} as const;

/**
 * Walk `value` and refuse anything past a structural bound.
 *
 * **Iterative**, with an explicit stack: recursion here would make a
 * deeply-nested payload a stack overflow — a whole-process failure reachable
 * from the embed — which is the resource/DoS defect this campaign found
 * pre-authentication in M9. The `seen` set makes a cyclic structure terminate,
 * and non-string keys (a `Symbol`, an index signature the caller treats as a
 * number) are refused rather than coerced.
 */
export function checkArgumentBounds(value: unknown): ArgumentBound | null {
  const seen = new Set<object>();
  const stack: Array<{ node: unknown; depth: number }> = [{ node: value, depth: 0 }];
  let nodes = 0;
  while (stack.length > 0) {
    const entry = stack.pop();
    if (entry === undefined) break;
    nodes += 1;
    if (nodes > ARGUMENT_LIMITS.maxNodes) return 'nodes';
    if (entry.depth > ARGUMENT_LIMITS.maxDepth) return 'depth';
    const { node } = entry;
    if (typeof node === 'string') {
      if (node.length > ARGUMENT_LIMITS.maxStringLength) return 'string_length';
      continue;
    }
    if (node === null || typeof node !== 'object') continue;
    if (seen.has(node)) return 'cycle';
    seen.add(node);
    if (Array.isArray(node)) {
      for (const member of node) stack.push({ node: member, depth: entry.depth + 1 });
      continue;
    }
    // `Object.getOwnPropertyNames` excludes symbols; a symbol-keyed member would
    // then be invisible to the schema check while still reaching a handler that
    // reflected over it. Refuse rather than ignore.
    if (Object.getOwnPropertySymbols(node).length > 0) return 'key_type';
    for (const key of Object.getOwnPropertyNames(node)) {
      stack.push({ node: (node as Record<string, unknown>)[key], depth: entry.depth + 1 });
    }
  }
  return null;
}

/** Whether `value` matches `type`. */
function matchesType(value: unknown, type: ToolParameterType): boolean {
  switch (type) {
    case 'string':
      return typeof value === 'string';
    case 'number':
      return typeof value === 'number' && Number.isFinite(value);
    case 'boolean':
      return typeof value === 'boolean';
    case 'array':
      return Array.isArray(value);
    case 'object':
      return value !== null && typeof value === 'object' && !Array.isArray(value);
  }
}

/** A monotonic clock, injected so the rate limiter is testable without sleeping. */
export type Clock = () => number;

/**
 * The site's enforcement layer.
 *
 * Constructed from a {@link FrozenToolManifest} and a {@link ConsentAgreement},
 * so every decision is taken from state the site froze **and** that state has
 * been compared against the manifest consent displayed.
 *
 * The agreement argument is the M14-residual-1 fix (TPWI M27). M13's
 * constructor took the frozen manifest and nothing else, which made the
 * comparison `@agent-harbor/embed-protocol` ships something a site could choose
 * to run. A `ConsentAgreement` has no public constructor and is minted only by
 * {@link initSiteEnforcement}, so the choice no longer exists: there is no way
 * to obtain this class without the agreement having held.
 */
export class SiteEnforcementLayer {
  readonly #frozen: FrozenToolManifest;
  readonly #agreement: ConsentAgreement;
  readonly #clock: Clock;
  readonly #tools: Map<string, ToolDescriptor>;
  readonly #calls = new Map<string, number[]>();
  readonly #log: InvocationRecord[] = [];

  constructor(
    frozen: FrozenToolManifest,
    agreement: ConsentAgreement,
    clock: Clock = () => Date.now(),
  ) {
    // The run-time half of the agreement requirement. The parameter TYPE stops
    // a TypeScript caller, but a plain-JavaScript site has no types to stop it
    // and used to receive a fully working layer from any object at all —
    // measured, `invoke` answered `{allowed: true}`. That is M14 residual 1's
    // own defect (an agreement check some sites simply do not run) reappearing
    // one language down, so it is refused here rather than documented.
    //
    // `ConsentAgreement.holds` is a private-field presence test, which cannot
    // be satisfied by a literal, a forged prototype or a Proxy.
    if (!ConsentAgreement.holds(agreement)) {
      throw new TypeError(
        'SiteEnforcementLayer requires a ConsentAgreement minted by initSiteEnforcement(): ' +
          'the consented manifest document and the site’s declaration must be reconciled before ' +
          'enforcement begins. Call initSiteEnforcement() instead of constructing a layer.',
      );
    }
    this.#frozen = frozen;
    this.#agreement = agreement;
    this.#clock = clock;
    this.#tools = new Map(frozen.manifest.tools.map(tool => [tool.name, tool]));
  }

  /** The manifest hash this layer initialized with. */
  get manifestHash(): string {
    return this.#frozen.hash;
  }

  /**
   * The canonical bytes of the consented manifest this layer agreed with — the
   * value `tool_manifest_hash` is taken over.
   *
   * Exposed so a site can log the exact document its enforcement was reconciled
   * to, rather than re-deriving it and comparing two derivations.
   */
  get consentedManifestCanonicalJson(): string {
    return this.#agreement.canonicalJson;
  }

  /** The site's invocation log, oldest first. */
  log(): readonly InvocationRecord[] {
    return this.#log;
  }

  /**
   * Decide one call, and record it.
   *
   * Every call is logged — accepted and refused alike — because "logs tool
   * invocations for the site" is about the site being able to see what the embed
   * tried, and a log of successes only cannot show an attack that was stopped.
   */
  invoke(call: ToolCall): EnforcementDecision {
    const decision = this.#decide(call);
    this.#log.push({
      at: this.#clock(),
      callId: call.callId,
      tool: call.tool,
      decision,
    });
    return decision;
  }

  #decide(call: ToolCall): EnforcementDecision {
    // The manifest-hash check runs FIRST. A call about a manifest this layer
    // never initialized with is refused before its tool name is looked up, so a
    // re-negotiated manifest cannot be probed for which tools it contains.
    if (call.manifestHash !== this.#frozen.hash) {
      return {
        allowed: false,
        refusal: {
          kind: 'manifest_hash_mismatch',
          expected: this.#frozen.hash,
          presented: call.manifestHash,
        },
      };
    }

    // The structural walk runs BEFORE the schema check, so hostile arguments are
    // refused without being traversed twice.
    const bound = checkArgumentBounds(call.arguments);
    if (bound !== null) {
      return { allowed: false, refusal: { kind: 'arguments_out_of_bounds', bound } };
    }

    const tool = this.#tools.get(call.tool);
    if (tool === undefined) {
      return { allowed: false, refusal: { kind: 'unregistered_tool', tool: call.tool } };
    }

    const declared = new Map(tool.parameters.map(parameter => [parameter.name, parameter]));
    for (const parameter of tool.parameters) {
      const present = Object.prototype.hasOwnProperty.call(call.arguments, parameter.name);
      if (!present) {
        if (parameter.required) {
          return {
            allowed: false,
            refusal: {
              kind: 'missing_required_argument',
              tool: tool.name,
              parameter: parameter.name,
            },
          };
        }
        continue;
      }
      if (!matchesType(call.arguments[parameter.name], parameter.type)) {
        return {
          allowed: false,
          refusal: {
            kind: 'argument_type_mismatch',
            tool: tool.name,
            parameter: parameter.name,
            expected: parameter.type,
          },
        };
      }
    }
    for (const key of Object.getOwnPropertyNames(call.arguments)) {
      if (!declared.has(key)) {
        return {
          allowed: false,
          refusal: { kind: 'unknown_argument', tool: tool.name, parameter: key },
        };
      }
    }

    // The rate limit is checked LAST, so a refused call does not consume budget
    // a legitimate one needs.
    const now = this.#clock();
    const window = this.#frozen.manifest.rateLimitWindowMs;
    const recent = (this.#calls.get(tool.name) ?? []).filter(at => now - at < window);
    if (recent.length >= tool.maxCallsPerWindow) {
      this.#calls.set(tool.name, recent);
      return {
        allowed: false,
        refusal: { kind: 'rate_limited', tool: tool.name, limit: tool.maxCallsPerWindow },
      };
    }
    recent.push(now);
    this.#calls.set(tool.name, recent);
    return { allowed: true };
  }
}
