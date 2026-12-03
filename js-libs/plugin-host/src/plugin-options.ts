// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Plugin options, host side (protocol 1.2; specs/Plugin-Framework.md § Plugin
 * Options, PF-AREQ2).
 *
 * A plugin declares its settings in its manifest's optional `options` array with
 * the fields of an Extension's `[[options]]` (specs/Extensions.md § Options &
 * Schema-Driven Dialogs): `key`, `type` (`string`, `bool`, `int`, `enum`,
 * `duration` or `json`; never `secret-ref`), `label`, `description`, `default`,
 * `enum`, `required` and `schema` (a JSON Schema for `json`). The values are the
 * `extensions.<name>.options.<key>` configuration keys, which the server projects
 * per tenant into the enablement file and sends again as `plugin/options` when a
 * configuration reload changes them.
 *
 * This module is the host's one interpreter of those values:
 * {@link resolvePluginOptions} turns a tenant's configured values into the frozen
 * object a plugin sees as `ctx.options` (every declared key with its configured
 * value or else its default; undeclared keys dropped; an invalid value replaced by
 * the default and reported as `plugin_option_invalid`; a required key with
 * neither reported as `plugin_option_missing`). A report names the plugin, the key
 * and the scope, never the value. {@link validateOptionDecls} is the install-time
 * check `planInstall` runs. Mirrors `crates/ah-plugin-protocol/src/plugin_options.rs`.
 */

import _Ajv2020, { type ValidateFunction } from 'ajv/dist/2020.js';
import { RE2JS } from 're2js';

// Same interop correction as `protocol.ts`: the default import is the module
// namespace under NodeNext; the runtime value is the constructor.
const Ajv2020 = _Ajv2020 as unknown as typeof _Ajv2020.default;

/** The option types a plugin manifest may declare. */
export const PLUGIN_OPTION_TYPES = ['string', 'bool', 'int', 'enum', 'duration', 'json'] as const;

/** A declared option type. */
export type PluginOptionType = (typeof PLUGIN_OPTION_TYPES)[number];

/** The diagnostic codes the host reports while resolving options. */
export const PLUGIN_OPTION_INVALID = 'plugin_option_invalid';
export const PLUGIN_OPTION_MISSING = 'plugin_option_missing';

/** One entry of a manifest's `options` array. */
export interface PluginOptionDecl {
  key: string;
  type: PluginOptionType;
  label?: string;
  description?: string;
  default?: unknown;
  enum?: string[];
  required?: boolean;
  /** A `json` option's JSON Schema (draft 2020-12). */
  schema?: unknown;
}

/** The resolved option values a plugin sees (`ctx.options`). */
export type PluginOptionValues = Readonly<Record<string, unknown>>;

/** A report about one option, raised while resolving. Never carries the value. */
export interface PluginOptionDiagnostic {
  code: typeof PLUGIN_OPTION_INVALID | typeof PLUGIN_OPTION_MISSING;
  plugin: string;
  key: string;
  /** `tenant:<id>` for a tenant-tier worker, `shared` for the shared tier. */
  scope: string;
}

/** The result of {@link resolvePluginOptions}. */
export interface ResolvedPluginOptions {
  options: PluginOptionValues;
  diagnostics: PluginOptionDiagnostic[];
}

// ---------------------------------------------------------------------------
// Value checks
// ---------------------------------------------------------------------------

/**
 * The regular-expression engine Ajv runs a schema's `pattern` (and
 * `patternProperties`, `propertyNames.pattern`) with: RE2JS, a linear-time
 * engine (a JavaScript port of RE2; https://github.com/le0pard/re2js), instead
 * of the backtracking `RegExp`.
 *
 * Why: a `json` option's schema is written by the plugin author, and the host
 * runs it here, on its main thread, over values a tenant writes
 * (`extensions.<name>.options.<key>`). With `RegExp`, a pattern such as
 * `^(a+)+$` takes exponential time on `aaaa…!`, so one tenant could stall the
 * host for every tenant. RE2 matches in time linear in the value, whatever the
 * pattern; it has no backreferences or lookaround, so a pattern that needs them
 * does not compile, and the declaration is refused at install (`planInstall`
 * runs {@link validateOptionDecls}), exactly as the Rust install check refuses
 * a pattern the linear-time `regex` crate cannot compile
 * (`crates/ah-plugin-protocol/src/plugin_options.rs`, `check_schema_patterns`).
 * Ajv's `code.regExp` option is the documented hook for this
 * (https://ajv.js.org/options.html#code-regexp). A JSON Schema `pattern` is an
 * unanchored search (https://json-schema.org/draft/2020-12/json-schema-validation#section-6.3.3),
 * which is what `RE2JS.test` does; `translateRegExp` maps the ECMA-262 spellings
 * RE2 lacks (such as `\/`) onto RE2 syntax.
 */
export function linearRegExp(
  pattern: string,
  flags: string,
): { test(input: string): boolean; toString(): string } {
  const re = RE2JS.compile(RE2JS.translateRegExp(pattern));
  return {
    test: (input: string) => re.test(input),
    // Ajv keys its compiled patterns by `toString()` (as it would a `RegExp`'s
    // `/source/flags`), so each pattern needs its own; a shared
    // `[object Object]` would make every pattern of a schema the first one.
    toString: () => `/${pattern}/${flags}`,
  };
}
// Ajv emits this name only in standalone code, which the host never generates.
linearRegExp.code = 'linearRegExp';

/** Compiled `json` schemas, by schema object identity. */
const compiled = new WeakMap<object, ValidateFunction>();

/**
 * Compile (once) a `json` option's schema; throws when it is not a schema.
 *
 * Each schema gets its own Ajv instance: a shared one registers every
 * schema's `$id`, so a second manifest object declaring the same `$id` (the
 * same plugin parsed again for another tenant, or another plugin) would fail
 * to compile ("already exists"), and one plugin's schema could `$ref` into
 * another's. Patterns run on {@link linearRegExp}.
 *
 * `format` is an annotation here, as in the Rust check (`jsonschema` does not
 * assert formats by default): `repository-url` (protocol 1.7, the field marking
 * `repositories.read` reads) is declared known so Ajv does not warn about it,
 * and the core refuses a URL with no canonical form when a plugin registers
 * interest in it.
 */
function schemaValidator(schema: unknown): ValidateFunction {
  const fresh = () =>
    new Ajv2020({
      strict: false,
      allErrors: false,
      code: { regExp: linearRegExp },
      formats: { 'repository-url': true },
    });
  if (typeof schema === 'boolean') return fresh().compile(schema);
  if (!schema || typeof schema !== 'object') throw new Error('a schema is an object or a boolean');
  let fn = compiled.get(schema);
  if (!fn) {
    fn = fresh().compile(schema as object);
    compiled.set(schema, fn);
  }
  return fn;
}

/** The configuration duration syntax: one whole number and at most one unit. */
const DURATION = /^(\d+)([smhd]?)$/;
const UNIT_SECONDS: Record<string, bigint> = { '': 1n, s: 1n, m: 60n, h: 3600n, d: 86400n };
const U64_MAX = (1n << 64n) - 1n;

/**
 * Whether `raw` is in the configuration duration syntax (`45s`, `30m`, `2h`,
 * `1d`; a bare number is seconds), exactly as `ah_config_types::duration`
 * parses it: surrounding whitespace allowed, `1h30m`, `1.5h` and `30 m`
 * malformed, a total beyond `u64` seconds an overflow.
 */
export function isConfigDuration(raw: string): boolean {
  const m = DURATION.exec(raw.trim());
  if (!m) return false;
  return BigInt(m[1]!) * UNIT_SECONDS[m[2]!]! <= U64_MAX;
}

/** Milliseconds of a valid duration string (see {@link isConfigDuration}). */
export function durationMs(raw: string): number | undefined {
  const m = DURATION.exec(raw.trim());
  if (!m) return undefined;
  return Number(m[1]) * Number(UNIT_SECONDS[m[2]!]!) * 1000;
}

const I64_MIN = -(1n << 63n);
const I64_MAX = (1n << 63n) - 1n;

/** A checked, normalized value, or the reason (never quoting the value). */
export type OptionCheck = { ok: true; value: unknown } | { ok: false; reason: string };

/**
 * Check one value against its declaration and return it normalized, as
 * `check_option_value` in Rust: a `bool` or `int` stored as a string (as
 * `ah extensions options --set` stores every value) becomes a boolean or a
 * number, and a `json` value stored as a string holding JSON is parsed when the
 * string itself does not satisfy the schema. A `duration` stays the string as
 * written.
 */
export function checkOptionValue(decl: PluginOptionDecl, value: unknown): OptionCheck {
  switch (decl.type) {
    case 'string':
      if (typeof value !== 'string') return { ok: false, reason: 'not a string' };
      if (value.length === 0) return { ok: false, reason: 'a string option must not be empty' };
      return { ok: true, value };
    case 'bool':
      if (typeof value === 'boolean') return { ok: true, value };
      if (value === 'true' || value === 'false') return { ok: true, value: value === 'true' };
      return { ok: false, reason: 'not a boolean' };
    case 'int': {
      if (typeof value === 'number') {
        return Number.isSafeInteger(value)
          ? { ok: true, value }
          : { ok: false, reason: 'not an integer' };
      }
      if (typeof value === 'string' && /^[+-]?\d+$/.test(value.trim())) {
        const n = BigInt(value.trim());
        if (n >= I64_MIN && n <= I64_MAX && Number.isSafeInteger(Number(n))) {
          return { ok: true, value: Number(n) };
        }
      }
      return { ok: false, reason: 'not an integer' };
    }
    case 'enum':
      return typeof value === 'string' && (decl.enum ?? []).includes(value)
        ? { ok: true, value }
        : { ok: false, reason: `not one of the enum values [${(decl.enum ?? []).join(', ')}]` };
    case 'duration':
      if (typeof value !== 'string') {
        return { ok: false, reason: 'not a duration string (write it quoted, e.g. "30m")' };
      }
      return isConfigDuration(value)
        ? { ok: true, value }
        : { ok: false, reason: 'not a duration' };
    case 'json': {
      if (decl.schema === undefined) return { ok: true, value };
      let validate: ValidateFunction;
      try {
        validate = schemaValidator(decl.schema);
      } catch {
        return { ok: false, reason: "the option's schema does not compile" };
      }
      if (validate(value)) return { ok: true, value };
      if (typeof value === 'string') {
        try {
          const parsed: unknown = JSON.parse(value);
          if (validate(parsed)) return { ok: true, value: parsed };
        } catch {
          // Not JSON: the string itself was already refused.
        }
      }
      return { ok: false, reason: "does not satisfy the option's schema" };
    }
    default:
      return { ok: false, reason: 'unknown option type' };
  }
}

// ---------------------------------------------------------------------------
// Declarations
// ---------------------------------------------------------------------------

/**
 * Parse and validate a manifest's `options` (absent: none). Returns the
 * declarations, with each `default` normalized, or the errors, each naming the
 * plugin and the option: an unknown type, `secret-ref`, a duplicate key, a
 * malformed field, an `enum` without values (or `enum` / `schema` on the wrong
 * type), a `schema` that does not compile, or a `default` invalid for its type.
 */
export function parseOptionDecls(
  pluginId: string,
  manifest: Record<string, unknown>,
): { decls: PluginOptionDecl[]; errors: string[] } {
  const raw = manifest['options'];
  const decls: PluginOptionDecl[] = [];
  const errors: string[] = [];
  if (raw === undefined) return { decls, errors };
  if (!Array.isArray(raw)) {
    return { decls, errors: [`plugin \`${pluginId}\`: \`options\` must be an array`] };
  }
  const seen = new Set<string>();
  raw.forEach((entry: unknown, index) => {
    const e = (entry && typeof entry === 'object' ? entry : {}) as Record<string, unknown>;
    const key = e['key'];
    if (typeof key !== 'string' || key.trim() === '') {
      errors.push(`plugin \`${pluginId}\`: option #${index} has no non-empty string \`key\``);
      return;
    }
    const fail = (why: string) => errors.push(`plugin \`${pluginId}\`: option \`${key}\` ${why}`);
    if (seen.has(key)) return fail('is declared twice');
    seen.add(key);
    const type = e['type'];
    if (type === 'secret-ref') {
      return fail(
        'has type `secret-ref`, which a plugin may not declare; a plugin reads a credential through the `secrets` capability',
      );
    }
    if (!(PLUGIN_OPTION_TYPES as readonly unknown[]).includes(type)) {
      return fail(`has unknown type \`${String(type)}\``);
    }
    const decl: PluginOptionDecl = { key, type: type as PluginOptionType };
    for (const field of ['label', 'description'] as const) {
      const v = e[field];
      if (v === undefined || v === null) continue;
      if (typeof v !== 'string') return fail(`has a malformed \`${field}\``);
      decl[field] = v;
    }
    if (e['required'] !== undefined && e['required'] !== null) {
      if (typeof e['required'] !== 'boolean') return fail('has a malformed `required`');
      decl.required = e['required'];
    }
    const enumValues = e['enum'];
    if (enumValues !== undefined && enumValues !== null) {
      if (!Array.isArray(enumValues) || !enumValues.every(v => typeof v === 'string')) {
        return fail('has a malformed `enum`');
      }
      if (enumValues.length > 0) decl.enum = enumValues as string[];
    }
    if (decl.type === 'enum' && !decl.enum)
      return fail('has type enum but declares no `enum` values');
    if (decl.type !== 'enum' && decl.enum)
      return fail('declares `enum` values but its type is not enum');
    const schema = e['schema'];
    if (schema !== undefined && schema !== null) {
      if (decl.type !== 'json') return fail('declares a `schema` but its type is not json');
      try {
        schemaValidator(schema);
      } catch (err) {
        return fail(
          `has an invalid \`schema\`: ${err instanceof Error ? err.message : String(err)}`,
        );
      }
      decl.schema = schema;
    }
    if (e['default'] !== undefined && e['default'] !== null) {
      const checked = checkOptionValue(decl, e['default']);
      if (!checked.ok) return fail(`has an invalid \`default\`: ${checked.reason}`);
      decl.default = checked.value;
    }
    decls.push(decl);
  });
  return { decls, errors };
}

/** The install-time errors of a manifest's `options` (empty: valid). */
export function validateOptionDecls(pluginId: string, manifest: Record<string, unknown>): string[] {
  return parseOptionDecls(pluginId, manifest).errors;
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

/** Freeze a value and everything it holds, so a plugin cannot mutate shared options. */
function deepFreeze<T>(value: T): T {
  if (value && typeof value === 'object' && !Object.isFrozen(value)) {
    for (const v of Object.values(value as Record<string, unknown>)) deepFreeze(v);
    Object.freeze(value);
  }
  return value;
}

/** A structural copy of a JSON value, so the plugin never shares the host's objects. */
function copyJson<T>(value: T): T {
  return value === undefined ? value : (JSON.parse(JSON.stringify(value)) as T);
}

/**
 * Resolve one worker's options: for every declared key, the configured value if
 * it is valid, else the default (keys with neither are absent; undeclared keys
 * are never passed). `configured` is the tenant's
 * `extensions.<name>.options` object; a shared-tier worker passes `undefined`
 * (it has no tenant, so it receives only the defaults). `scope` names where the
 * values came from in a report (`tenant:<id>` or `shared`).
 */
export function resolvePluginOptions(
  pluginId: string,
  decls: readonly PluginOptionDecl[],
  configured: Readonly<Record<string, unknown>> | undefined,
  scope: string,
): ResolvedPluginOptions {
  const options: Record<string, unknown> = {};
  const diagnostics: PluginOptionDiagnostic[] = [];
  for (const decl of decls) {
    const has = configured !== undefined && Object.hasOwn(configured, decl.key);
    const raw = has ? configured[decl.key] : undefined;
    if (has && raw !== null && raw !== undefined) {
      const checked = checkOptionValue(decl, raw);
      if (checked.ok) {
        options[decl.key] = copyJson(checked.value);
        continue;
      }
      diagnostics.push({ code: PLUGIN_OPTION_INVALID, plugin: pluginId, key: decl.key, scope });
    }
    if (decl.default !== undefined) {
      options[decl.key] = copyJson(decl.default);
    } else if (decl.required) {
      diagnostics.push({ code: PLUGIN_OPTION_MISSING, plugin: pluginId, key: decl.key, scope });
    }
  }
  return { options: deepFreeze(options), diagnostics };
}

/**
 * The defaults-only options of a plugin, for a host with no configuration (the
 * batch host, a live session) or a shared-tier worker. A manifest whose options
 * are invalid declares nothing usable, so its plugin gets an empty object.
 */
export function defaultPluginOptions(
  pluginId: string,
  manifest: Record<string, unknown>,
): PluginOptionValues {
  const { decls, errors } = parseOptionDecls(pluginId, manifest);
  if (errors.length > 0) return deepFreeze({});
  return resolvePluginOptions(pluginId, decls, undefined, 'shared').options;
}

/** Whether two resolved option objects hold the same values. */
export function sameOptionValues(a: PluginOptionValues, b: PluginOptionValues): boolean {
  return JSON.stringify(sortKeys(a)) === JSON.stringify(sortKeys(b));
}

function sortKeys(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(sortKeys);
  if (value && typeof value === 'object') {
    return Object.fromEntries(
      Object.keys(value)
        .sort()
        .map(k => [k, sortKeys((value as Record<string, unknown>)[k])]),
    );
  }
  return value;
}

/** Render a diagnostic as the host's report line (no value, by construction). */
export function formatOptionDiagnostic(d: PluginOptionDiagnostic): string {
  return `${d.code} plugin=${d.plugin} key=${d.key} scope=${d.scope}`;
}
