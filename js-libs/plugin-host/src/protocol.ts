// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The versioned Plugin Protocol, producer (host) side.
 *
 * Validation uses the *same* JSON Schema file the Rust core validates against
 * (`crates/ah-plugin-protocol/schemas/plugin-protocol.schema.json`), so a
 * contract change fails loudly on both producer and consumer sides. Per AMPA
 * discipline, message params allow additional properties: unknown fields sent by
 * a newer-minor plugin are preserved, never rejected.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import _Ajv2020, { type ValidateFunction } from 'ajv/dist/2020.js';

// Ajv ships CommonJS with an ESM-style default export; under NodeNext the default
// import resolves to the module namespace rather than the constructor, so reach
// the class via `.default`. The runtime value is already the constructor (this is
// a type-only correction), which is why the interop cast is safe.
const Ajv2020 = _Ajv2020 as unknown as typeof _Ajv2020.default;

/** The protocol version this host build implements. */
export const PROTOCOL_MAJOR = 1;
/**
 * The highest minor of {@link PROTOCOL_MAJOR} this host understands: 8. Minor 1
 * is the `slot/upsert` method and the manifest's slot `location`; minor 2 is the
 * 2026-11-11 additions (specs/Plugin-Framework.md § Plugin Protocol), the
 * optional `span` on `panels[]` and `panel/web/frame`, plugin options and
 * `plugin/options`; minor 3 is the 2026-11-22 `sessions.read` capability
 * (§ Host Capabilities): the manifest's `capabilities.sessions` and the
 * `sessions/query` / `sessions/result` pair; minor 4 is the 2026-11-23
 * per-viewer status row content (§ Per-viewer slot content): `session` and
 * `view` on `contribution/open` and `viewer` on `contribution/close`; minor 5
 * is the 2026-11-25 intents layer (specs/Intents.md): the `intent/run` /
 * `intent/result` pair behind `ctx.intents.run` and the `intent` slot action;
 * minor 6 is the 2026-11-22 core providers (§ Services and Composition, "Core
 * providers"): a `service/invoke` to a provider the core implements
 * (`core:github`, the server's own `forge.provider@1.1`) goes to the core
 * tagged with the consumer's tenant, with the calling `plugin` and the
 * `provider`, and the core's `service/result` echoes the `plugin` and names a
 * failure's `code`; minor 7 is the `repositories.read` capability (RSF-M3,
 * § Host Capabilities, "Repositories read"): the manifest's
 * `capabilities.repositories` and the `repositories/query` /
 * `repositories/result` pair behind `ctx.repositories.query`; minor 8 is its
 * extension (RSF-M4): the query's optional `branchPrefix`, the
 * `repositories/compare` / `repositories/compare-result` pair behind
 * `ctx.repositories.compare`, and the `repositories/changed` notification
 * behind `ctx.repositories.onChanged`.
 */
export const PROTOCOL_MINOR = 8;

/** Absolute path to the shared JSON Schema (single source of truth). */
export const SHARED_SCHEMA_PATH = fileURLToPath(
  new URL(
    '../../../crates/ah-plugin-protocol/schemas/plugin-protocol.schema.json',
    import.meta.url,
  ),
);

/** The shared protocol schema, parsed. */
export function schema(): unknown {
  return JSON.parse(readFileSync(SHARED_SCHEMA_PATH, 'utf8'));
}

let cachedValidator: ValidateFunction | undefined;

/** Compile (once) an Ajv validator for the shared schema. */
export function validator(): ValidateFunction {
  if (!cachedValidator) {
    const ajv = new Ajv2020({ allErrors: true, strict: false });
    cachedValidator = ajv.compile(schema() as object);
  }
  return cachedValidator;
}

/** A JSON-RPC-style Plugin Protocol message envelope. */
export interface Message {
  id?: string | number | null;
  method: string;
  params: Record<string, unknown>;
}

/** Validate a single message against the shared schema. */
export function validateMessage(msg: unknown): { valid: boolean; errors: string[] } {
  const v = validator();
  const valid = v(msg) as boolean;
  const errors = (v.errors ?? []).map(
    e => `${e.instancePath || '(root)'} ${e.message ?? 'invalid'}`,
  );
  return { valid, errors };
}

/** Parsed `major.minor`, or `undefined` when unparseable. */
function parseVersion(v: string): { major: number; minor: number } | undefined {
  const parts = v.trim().split('.');
  const major = Number.parseInt(parts[0] ?? '', 10);
  if (Number.isNaN(major)) return undefined;
  const minor = parts.length > 1 ? Number.parseInt(parts[1] ?? '', 10) : 0;
  if (Number.isNaN(minor)) return undefined;
  return { major, minor };
}

/** The result of negotiating a protocol version with a peer. */
export type Negotiation =
  | { agreed: true; major: number; minor: number; version: string }
  | { agreed: false; peerMajor: number; hostMajor: number };

/**
 * Negotiate a protocol version against a peer's advertised version. Same-major
 * is required; the agreed minor is the lower of the two, so a newer-minor peer
 * transparently negotiates **down** to this host's minor.
 */
export function negotiate(peer: string): Negotiation {
  const parsed = parseVersion(peer);
  if (!parsed || parsed.major !== PROTOCOL_MAJOR) {
    return {
      agreed: false,
      peerMajor: parsed?.major ?? 0,
      hostMajor: PROTOCOL_MAJOR,
    };
  }
  const minor = Math.min(parsed.minor, PROTOCOL_MINOR);
  return { agreed: true, major: parsed.major, minor, version: `${parsed.major}.${minor}` };
}
