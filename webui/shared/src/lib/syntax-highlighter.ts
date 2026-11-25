/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Syntax highlighting service using Shiki.
 *
 * Theme-aware code highlighting for every theme
 * (specs/Design-System/Themes.md THM-4).
 *
 * Used by:
 * - CodeBlock (markdown code snippets from agents)
 * - DiffViewer (file diffs with per-line highlighting)
 *
 * Uses Shiki's CSS-variables theme: every token is coloured
 * `var(--syntax-token-<kind>)`, which app.css sets from the theme's tokens,
 * so each theme has its own syntax colours and switching needs no
 * re-highlighting.
 *
 * Uses Shiki's JavaScript regex engine rather than the default Oniguruma WASM
 * engine: the daemon serves the WebUI with a Content-Security-Policy whose
 * `script-src` has no `'wasm-unsafe-eval'`, so compiling the WASM engine fails
 * and every block silently falls back to plain text. `forgiving` skips the
 * rare grammar patterns the JS engine cannot translate instead of failing the
 * whole language. See https://shiki.style/guide/regex-engines.
 */

import {
  createCssVariablesTheme,
  createHighlighter,
  type Highlighter,
  type BundledLanguage,
} from 'shiki';
import { createJavaScriptRegexEngine } from 'shiki/engine/javascript';

/** The one Shiki theme: colours are `var(--syntax-…)`, set per theme in app.css. */
const SYNTAX_THEME = createCssVariablesTheme({
  name: 'ah-syntax',
  variablePrefix: '--syntax-',
  fontStyle: true,
});

let highlighterPromise: Promise<Highlighter> | null = null;

/** Lazy-load the highlighter (Shiki bundles are large, load on demand) */
export async function getHighlighter(): Promise<Highlighter> {
  if (!highlighterPromise) {
    highlighterPromise = createHighlighter({
      engine: createJavaScriptRegexEngine({ forgiving: true }),
      themes: [SYNTAX_THEME],
      // Load common languages. Others will be loaded on demand.
      langs: [
        'typescript',
        'javascript',
        'rust',
        'python',
        'bash',
        'shell',
        'json',
        'yaml',
        'toml',
        'html',
        'css',
        'sql',
        'go',
        'c',
        'cpp',
        'java',
        'ruby',
        'php',
        'markdown',
        'diff',
        'nix',
      ],
    });
  }
  return highlighterPromise;
}

/**
 * Highlight code. Returns an HTML string whose colours are CSS variables, so
 * the same HTML renders in every theme.
 */
export async function highlightCode(code: string, language?: string): Promise<string> {
  try {
    const highlighter = await getHighlighter();
    const lang = await ensureLanguage(highlighter, language);

    return highlighter.codeToHtml(code, {
      lang: lang || 'text',
      theme: SYNTAX_THEME.name!,
    });
  } catch {
    return escapeHtml(code);
  }
}

/**
 * Highlight code and return individual lines as HTML strings.
 *
 * Used by DiffViewer to highlight each line independently while
 * preserving cross-line token context (e.g., multi-line strings).
 *
 * The approach: highlight the full block, then split the output by lines.
 * This preserves Shiki's stateful tokenization across lines.
 *
 * @param code - Full source code to highlight
 * @param language - Language identifier (e.g., 'typescript', 'rust')
 * @returns Array of HTML strings, one per line. Falls back to escaped text.
 */
export async function highlightLines(code: string, language?: string): Promise<string[]> {
  try {
    const highlighter = await getHighlighter();
    const lang = await ensureLanguage(highlighter, language);

    // Highlight the full block and extract per-line HTML
    const html = highlighter.codeToHtml(code, {
      lang: lang || 'text',
      theme: SYNTAX_THEME.name!,
    });

    // Shiki wraps each line in <span class="line">...tokens...</span>
    // Split on the line marker and extract inner HTML
    const parts = html.split('<span class="line">');
    const lines: string[] = [];
    for (let i = 1; i < parts.length; i++) {
      // Each part ends with </span> (closing the line span), strip it
      const part = parts[i]!;
      const endIdx = part.lastIndexOf('</span>');
      lines.push(endIdx >= 0 ? part.substring(0, endIdx) : part);
    }

    return lines.length > 0 ? lines : code.split('\n').map(line => escapeHtml(line));
  } catch {
    return code.split('\n').map(line => escapeHtml(line));
  }
}

/**
 * Infer language from a file path extension.
 */
export function languageFromPath(filePath: string): string | undefined {
  const ext = filePath.split('.').pop()?.toLowerCase();
  if (!ext) return undefined;
  return normalizeLanguage(ext);
}

// =============================================================================
// Internal helpers
// =============================================================================

async function ensureLanguage(
  highlighter: Highlighter,
  language?: string,
): Promise<string | undefined> {
  const lang = normalizeLanguage(language);
  if (!lang) return undefined;

  const loadedLangs = highlighter.getLoadedLanguages();
  if (!loadedLangs.includes(lang as BundledLanguage)) {
    try {
      await highlighter.loadLanguage(lang as BundledLanguage);
    } catch {
      return undefined;
    }
  }
  return lang;
}

function normalizeLanguage(lang?: string): string | undefined {
  if (!lang) return undefined;
  const lower = lang.toLowerCase().trim();
  const aliases: Record<string, string> = {
    ts: 'typescript',
    tsx: 'tsx',
    js: 'javascript',
    jsx: 'jsx',
    py: 'python',
    rb: 'ruby',
    sh: 'bash',
    zsh: 'bash',
    fish: 'bash',
    yml: 'yaml',
    rs: 'rust',
    md: 'markdown',
    dockerfile: 'docker',
    plaintext: 'text',
    plain: 'text',
    txt: 'text',
    '': 'text',
  };
  return aliases[lower] ?? lower;
}

export function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}
