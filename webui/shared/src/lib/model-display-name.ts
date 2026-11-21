/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A model id said the way people say it: `claude-opus-4-7` → "Opus 4.7",
 * `gpt-5.1-codex` → "GPT 5.1 Codex", `anthropic/claude-sonnet-4-5-20250929`
 * → "Sonnet 4.5". Every WebUI surface that names a model goes through this
 * one mapping and puts the full id in the name's tooltip.
 *
 * The mapping is data: assets/model-names.json (its `$comment` states the
 * algorithm), the table the TUI reads too. Rules for the families, an
 * exceptions table for the names the rules get wrong, the provider prefixes
 * and date suffixes that are dropped.
 */

import tableText from '../../../../assets/model-names.json?raw';

interface ModelNameRule {
  family: string;
  match: string;
  name: string;
  casing?: 'none' | 'words';
}

interface ModelNameTable {
  notModels: string[];
  strip: string[];
  exceptions: Record<string, string>;
  rules: ModelNameRule[];
  words: Record<string, string>;
}

const table = JSON.parse(tableText) as ModelNameTable;
const notModels = new Set(table.notModels);
const strips = table.strip.map(source => new RegExp(source));
const rules = table.rules.map(rule => ({ ...rule, re: new RegExp(rule.match) }));

/** The id without its provider prefix and date suffix (step 2 of the table's algorithm). */
export function canonicalModelId(model: string): string {
  let id = model.trim().toLowerCase();
  for (const strip of strips) id = id.replace(strip, '');
  return id;
}

function caseWords(text: string): string {
  return text
    .split(/[\s_-]+/)
    .filter(Boolean)
    .map(word => {
      const known = table.words[word];
      if (known !== undefined) return known;
      if (/^\d+(?:\.\d+)?[bkm]$/.test(word)) return word.toUpperCase();
      if (/^[a-z]/.test(word)) return word.charAt(0).toUpperCase() + word.slice(1);
      return word;
    })
    .join(' ');
}

/**
 * The user-facing name of a model id; '' when there is none (an empty id,
 * `unknown`). An id no rule knows is still cased word by word.
 */
export function modelDisplayName(model: string | null | undefined): string {
  if (typeof model !== 'string') return '';
  const raw = model.trim().toLowerCase();
  if (!raw || notModels.has(raw)) return '';
  const id = canonicalModelId(raw);
  if (!id || notModels.has(id)) return '';
  const exception = table.exceptions[id];
  if (exception !== undefined) return exception;
  for (const rule of rules) {
    if (!rule.re.test(id)) continue;
    const text = id.replace(rule.re, rule.name);
    return rule.casing === 'none' ? text : caseWords(text);
  }
  return caseWords(id);
}

/** The name a surface shows: the display name, else the id as given (never empty for an id). */
export function modelLabel(model: string | null | undefined): string {
  return modelDisplayName(model) || (typeof model === 'string' ? model.trim() : '');
}

/** The tooltip of a shown model name: the full id. */
export function modelTooltip(model: string | null | undefined): string | undefined {
  const id = typeof model === 'string' ? model.trim() : '';
  return id || undefined;
}
