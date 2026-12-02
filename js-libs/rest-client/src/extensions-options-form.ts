/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * EX13 — the first SCHEMA-DRIVEN form in the product. This module turns an
 * Extension's `[[options]]` schema (EX10) into a framework-agnostic form model (one
 * typed control per option) and validates a candidate option map against it
 * (required + enum + int/bool type constraints), so the WebUI settings dialog,
 * the launch-options dialog, and any other renderer share ONE definition of how
 * the schema drives the form.
 *
 * The form model is pure data (no DOM), so it is unit-testable under vitest and
 * reusable by React/native renderers alike.
 */

import type { ExtensionOptionSchema } from './types.js';

/** The control kind a renderer should draw for one option field. */
export type OptionControlKind = 'text' | 'checkbox' | 'number' | 'select' | 'secret';

/** One rendered field of the schema-driven options form. */
export interface OptionFormField {
  /** The option key. */
  key: string;
  /** The control kind to render. */
  control: OptionControlKind;
  /** The declared label (falls back to the key). */
  label: string;
  /** Optional help text. */
  description?: string;
  /** Whether a value is required. */
  required: boolean;
  /** The default value (stringified), if declared. */
  default?: string;
  /** The allowed values for a `select` (enum) control. */
  choices?: string[];
  /** True for a `secret-ref` option — the control picks a vault credential and
   *  never carries a plaintext secret. */
  secretRef: boolean;
}

/** Map an option type to the control a renderer should draw. */
function controlFor(type: ExtensionOptionSchema['type']): OptionControlKind {
  switch (type) {
    case 'bool':
      return 'checkbox';
    case 'int':
      return 'number';
    case 'enum':
      return 'select';
    case 'secret-ref':
      return 'secret';
    case 'string':
    default:
      return 'text';
  }
}

/**
 * Build the schema-driven form model: one {@link OptionFormField} per declared
 * option, in schema order. This is the single renderer-agnostic projection the
 * settings + launch-options dialogs both consume.
 */
export function buildOptionsForm(schema: ExtensionOptionSchema[]): OptionFormField[] {
  return schema.map(opt => ({
    key: opt.key,
    control: controlFor(opt.type),
    label: opt.label ?? opt.key,
    ...(opt.description === undefined ? {} : { description: opt.description }),
    required: opt.required ?? false,
    ...(opt.default === undefined ? {} : { default: opt.default }),
    ...(opt.type === 'enum' ? { choices: opt.enum ?? [] } : {}),
    secretRef: opt.type === 'secret-ref',
  }));
}

/** A per-field validation error, keyed by option key. */
export type OptionValidationErrors = Record<string, string>;

/**
 * Validate a candidate option map against the schema (EX13 schema-driven
 * validation), returning a per-key error map (empty when valid):
 *
 * - an unknown key (not in the schema) is rejected;
 * - a `bool` value must be `'true'`/`'false'`;
 * - an `int` value must parse as an integer;
 * - an `enum` value must be one of the declared allowed values;
 * - a `duration` value must be in the configuration duration syntax: a whole
 *   number followed by at most one of `s`, `m`, `h`, `d` (a bare number is
 *   seconds), as the Rust validator accepts (`ah_config_types::duration`);
 * - a `required` option with neither a provided value nor a declared default is
 *   rejected as missing.
 *
 * `secret-ref` and `string` accept any non-empty value; a `secret-ref` value is
 * the vault credential reference (never a plaintext secret).
 */
export function validateExtensionOptions(
  schema: ExtensionOptionSchema[],
  values: Record<string, string>,
): OptionValidationErrors {
  const errors: OptionValidationErrors = {};
  const byKey = new Map(schema.map(o => [o.key, o]));

  for (const key of Object.keys(values)) {
    if (!byKey.has(key)) {
      errors[key] = `unknown option key '${key}'`;
    }
  }

  for (const opt of schema) {
    const provided = values[opt.key];
    const hasValue = provided !== undefined && provided !== '';

    if (!hasValue) {
      if (opt.required && opt.default === undefined) {
        errors[opt.key] = `option '${opt.key}' is required`;
      }
      continue;
    }

    switch (opt.type) {
      case 'bool':
        if (provided !== 'true' && provided !== 'false') {
          errors[opt.key] = `option '${opt.key}' must be 'true' or 'false'`;
        }
        break;
      case 'int':
        if (!/^-?\d+$/.test(provided)) {
          errors[opt.key] = `option '${opt.key}' must be an integer`;
        }
        break;
      case 'enum':
        if (!(opt.enum ?? []).includes(provided)) {
          errors[opt.key] = `option '${opt.key}' must be one of [${(opt.enum ?? []).join(', ')}]`;
        }
        break;
      case 'duration':
        if (!/^\d+[smhd]?$/.test(provided.trim())) {
          errors[opt.key] = `option '${opt.key}' must be a duration such as 45s, 30m, 2h or 1d`;
        }
        break;
      case 'string':
      case 'secret-ref':
      default:
        break;
    }
  }

  return errors;
}

/** Whether a validation-error map is empty (the form is valid). */
export function isOptionsValid(errors: OptionValidationErrors): boolean {
  return Object.keys(errors).length === 0;
}

/**
 * Resolve the effective option map the way the launch-options dialog does:
 * declared defaults, overlaid by the stored scope values, overlaid by the
 * per-task overrides (per-task wins). Only declared options are included.
 */
export function resolveEffectiveOptions(
  schema: ExtensionOptionSchema[],
  stored: Record<string, string>,
  perTask: Record<string, string> = {},
): Record<string, string> {
  const out: Record<string, string> = {};
  for (const opt of schema) {
    const perTaskValue = perTask[opt.key];
    const storedValue = stored[opt.key];
    if (perTaskValue !== undefined) {
      out[opt.key] = perTaskValue;
    } else if (storedValue !== undefined) {
      out[opt.key] = storedValue;
    } else if (opt.default !== undefined) {
      out[opt.key] = opt.default;
    }
  }
  return out;
}
