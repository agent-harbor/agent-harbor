/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Asciicast files the TUI design stories play: the native agents' own TUIs
 * (`native-casts/<agent>[-idle].cast.gz`, recorded through the scenario proxy
 * at 120x40) and the hand-authored design-direction casts
 * (`design/<direction>/<variant>[-reduced].cast.gz`, written by
 * `design/generate.py`). They are stored gzipped (the first 24 native casts are
 * 5 MB as text, 0.3 MB gzipped; one is over the repository's 1 MB file limit) and
 * fetched as URLs, so a story loads only the casts it plays.
 */

import { parseAsciicast, type TermCast } from './cast';

const NATIVE = import.meta.glob('./native-casts/*.cast.gz', {
  query: '?url',
  import: 'default',
  eager: true,
}) as Record<string, string>;

const DESIGN = import.meta.glob('./design/*/*.cast.gz', {
  query: '?url',
  import: 'default',
  eager: true,
}) as Record<string, string>;

/** The agents whose TUIs were recorded, in the study's order. */
export const NATIVE_AGENTS = [
  'grok',
  'opencode',
  'crush',
  'claude',
  'codex',
  'copilot',
  'gemini',
  'goose',
  'cursor',
  'qwen',
  'minimax',
  'amp',
  // Agents with no Agent Harbor adapter, recorded through the scenario proxy
  // by a generic PTY driver (numtide llm-agents.nix 703363a2be47, nixpkgs
  // 9166c1c574e3 for Aider): their own TUIs against a placeholder key.
  'pi',
  'kimi',
  'muse',
  'codebuddy',
  'kilo',
  'cline',
  'omp',
  'maki',
  'forge',
  'jcode',
  'nanocoder',
  'reasonix',
  'aider',
  'vibe',
  'command-code',
  'junie',
  'letta',
  'every-code',
] as const;
export type NativeAgent = (typeof NATIVE_AGENTS)[number];

export function nativeCastUrl(agent: string, idle: boolean): string | undefined {
  return NATIVE[`./native-casts/${agent}${idle ? '-idle' : ''}.cast.gz`];
}

export function designCastUrl(direction: string, variant: string): string | undefined {
  return DESIGN[`./design/${direction}/${variant}.cast.gz`];
}

/** The text of a cast file: gunzipped when it is gzip (whatever the server's headers did). */
export async function castText(url: string): Promise<string> {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`${url}: HTTP ${response.status}`);
  const buffer = await response.arrayBuffer();
  const bytes = new Uint8Array(buffer);
  if (bytes[0] !== 0x1f || bytes[1] !== 0x8b) return new TextDecoder().decode(bytes);
  const stream = new Blob([buffer]).stream().pipeThrough(new DecompressionStream('gzip'));
  return new Response(stream).text();
}

export async function loadCastFile(url: string): Promise<TermCast> {
  return parseAsciicast(await castText(url));
}
