// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * X6 — the versioned **conformance / mock harness**, host side.
 *
 * This is the reusable contract test-kit a plugin author runs against a pinned
 * contract version: a **host mock** ({@link MockHost}) that validates producer
 * packets against a version's schema with no running core, a **plugin mock**
 * ({@link MockPlugin}) that replays the frozen golden set, and a
 * **compatibility checker** ({@link checkCompatibility}) that classifies a
 * candidate contract against the frozen v1 baseline as additive (a legal new
 * minor) or breaking (a required major bump).
 *
 * It mirrors the Rust `ah_plugin_protocol::conformance` module so the published
 * kit behaves identically whichever side an author validates from. The framework
 * stays behind `experimental.plugins`; X6 freezes the contract surface, not the
 * feature.
 */

import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import _Ajv2020, { type ValidateFunction } from 'ajv/dist/2020.js';
import { PROTOCOL_MAJOR, PROTOCOL_MINOR, schema as sharedSchema } from './protocol.js';

const Ajv2020 = _Ajv2020 as unknown as typeof _Ajv2020.default;

/** The frozen v1 contract major/minor (mirrors the Rust constants). */
export const CONTRACT_MAJOR = PROTOCOL_MAJOR;
export const CONTRACT_MINOR = PROTOCOL_MINOR;

/** The service interfaces frozen at v1, `[name, major]`. */
export const FROZEN_SERVICE_INTERFACES: ReadonlyArray<readonly [string, number]> = [
  ['forge.provider', 1],
  ['ci.provider', 1],
];

/** The four extension-point contracts frozen at v1. */
export const FROZEN_EXTENSION_POINTS: readonly string[] = [
  'panel',
  'inbox-item',
  'activity-feed',
  'slot',
];

/** Directory holding the shared golden protocol packets (single source of truth). */
export const GOLDENS_DIR = fileURLToPath(
  new URL('../../../crates/ah-plugin-protocol/fixtures/goldens', import.meta.url),
);

/** Load every golden packet, parsed, keyed by name. */
export function loadGoldens(): Record<string, unknown> {
  const out: Record<string, unknown> = {};
  for (const entry of readdirSync(GOLDENS_DIR).sort()) {
    if (!entry.endsWith('.json')) continue;
    const name = entry.slice(0, -'.json'.length);
    out[name] = JSON.parse(readFileSync(join(GOLDENS_DIR, entry), 'utf8'));
  }
  return out;
}

function compile(schema: unknown): ValidateFunction {
  const ajv = new Ajv2020({ allErrors: true, strict: false });
  return ajv.compile(schema as object);
}

/** A mock host for a contract version: validates packets against its schema. */
export class MockHost {
  private readonly validate: ValidateFunction;

  constructor(schema: unknown) {
    this.validate = compile(schema);
  }

  /** A mock host speaking the current (frozen v1) contract. */
  static atV1(): MockHost {
    return new MockHost(sharedSchema());
  }

  /** Whether the host accepts a packet, with validation errors on rejection. */
  accepts(packet: unknown): { ok: boolean; errors: string[] } {
    const ok = this.validate(packet) as boolean;
    const errors = (this.validate.errors ?? []).map(
      e => `${e.instancePath || '(root)'} ${e.message ?? 'invalid'}`,
    );
    return { ok, errors };
  }
}

/** A mock plugin: named producer packets to run against a {@link MockHost}. */
export class MockPlugin {
  constructor(readonly packets: ReadonlyArray<readonly [string, unknown]>) {}

  /** A conformant v1 plugin: every frozen golden packet. */
  static conformantV1(): MockPlugin {
    return new MockPlugin(Object.entries(loadGoldens()));
  }
}

/** The result of running a plugin mock against a host mock. */
export interface ConformanceReport {
  checked: number;
  failures: Array<{ name: string; errors: string[] }>;
  passed: boolean;
}

/** Run every packet a plugin produces through a host mock at some contract version. */
export function runConformance(plugin: MockPlugin, host: MockHost): ConformanceReport {
  const failures: Array<{ name: string; errors: string[] }> = [];
  for (const [name, packet] of plugin.packets) {
    const r = host.accepts(packet);
    if (!r.ok) failures.push({ name, errors: r.errors });
  }
  return { checked: plugin.packets.length, failures, passed: failures.length === 0 };
}

// ---------------------------------------------------------------------------
// Compatibility checker: additive (compatible) vs breaking.
// ---------------------------------------------------------------------------

export type BreakKind =
  | 'removed-definition'
  | 'removed-property'
  | 'new-required-field'
  | 'changed-property-type'
  | 'golden-rejected';

export interface BreakingChange {
  location: string;
  kind: BreakKind;
  detail: string;
}

export interface Compatibility {
  breaking: boolean;
  changes: BreakingChange[];
}

function defsOf(schema: unknown): Record<string, any> {
  return ((schema as any)?.['$defs'] as Record<string, any>) ?? {};
}

/**
 * Compare a candidate contract schema against the frozen baseline (schema +
 * goldens) and decide additive vs breaking, combining a structural `$defs` diff
 * (new required fields, removed/retyped properties, removed definitions) with
 * golden re-validation (a frozen producer packet that no longer validates).
 */
export function checkCompatibility(
  baselineSchema: unknown,
  baselineGoldens: Record<string, unknown>,
  candidateSchema: unknown,
): Compatibility {
  const changes: BreakingChange[] = [];
  const baseDefs = defsOf(baselineSchema);
  const candDefs = defsOf(candidateSchema);

  for (const [name, baseDef] of Object.entries(baseDefs)) {
    const candDef = candDefs[name];
    if (!candDef) {
      changes.push({
        location: name,
        kind: 'removed-definition',
        detail: `definition \`${name}\` removed`,
      });
      continue;
    }
    const baseReq: string[] = baseDef.required ?? [];
    const candReq: string[] = candDef.required ?? [];
    for (const req of candReq) {
      if (!baseReq.includes(req)) {
        changes.push({
          location: name,
          kind: 'new-required-field',
          detail: `\`${name}.${req}\` became required`,
        });
      }
    }
    const baseProps: Record<string, any> = baseDef.properties ?? {};
    const candProps: Record<string, any> = candDef.properties ?? {};
    for (const [prop, baseProp] of Object.entries(baseProps)) {
      const candProp = candProps[prop];
      if (candProp === undefined) {
        changes.push({
          location: name,
          kind: 'removed-property',
          detail: `property \`${name}.${prop}\` removed`,
        });
      } else if (
        baseProp.type !== undefined &&
        JSON.stringify(baseProp.type) !== JSON.stringify(candProp.type)
      ) {
        changes.push({
          location: name,
          kind: 'changed-property-type',
          detail: `property \`${name}.${prop}\` type changed`,
        });
      }
    }
  }

  // Golden re-validation.
  try {
    const validate = compile(candidateSchema);
    for (const [name, packet] of Object.entries(baselineGoldens)) {
      if (!(validate(packet) as boolean)) {
        const errs = (validate.errors ?? []).map(
          e => `${e.instancePath || '(root)'} ${e.message ?? 'invalid'}`,
        );
        changes.push({
          location: name,
          kind: 'golden-rejected',
          detail: `golden \`${name}\` no longer validates: ${errs.join('; ')}`,
        });
      }
    }
  } catch (e) {
    changes.push({
      location: '<schema>',
      kind: 'golden-rejected',
      detail: `candidate schema does not compile: ${String(e)}`,
    });
  }

  return { breaking: changes.length > 0, changes };
}
