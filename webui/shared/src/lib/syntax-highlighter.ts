/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Syntax highlighting service using Shiki.
 *
 * Provides theme-aware code highlighting that works with both
 * dark (Neon Cyan) and light (Figma Clean) themes.
 *
 * Used by:
 * - CodeBlock (markdown code snippets from agents)
 * - DiffViewer (file diffs with per-line highlighting)
 *
 * Uses Shiki's dual-theme support to generate HTML with CSS variables,
 * so theme switching works without re-highlighting.
 *
 * Uses Shiki's JavaScript regex engine rather than the default Oniguruma WASM
 * engine: the daemon serves the WebUI with a Content-Security-Policy whose
 * `script-src` has no `'wasm-unsafe-eval'`, so compiling the WASM engine fails
 * and every block silently falls back to plain text. `forgiving` skips the
 * rare grammar patterns the JS engine cannot translate instead of failing the
 * whole language. See https://shiki.style/guide/regex-engines.
 */

import { createHighlighter, type Highlighter, type BundledLanguage } from 'shiki';
import { createJavaScriptRegexEngine } from 'shiki/engine/javascript';

/**
 * Both GitHub themes colour comments #6a737d: 2.8:1 on the dark theme's
 * added-line tint and 4.1:1 on the light one's. Their own lighter / darker
 * greys keep comments quiet and AA (>= 4.5:1) on every diff tint (RSB-32).
 */
const COMMENT_COLOR_REPLACEMENTS = {
  'github-dark': { '#6a737d': '#959da5' },
  'github-light': { '#6a737d': '#57606a' },
};

let highlighterPromise: Promise<Highlighter> | null = null;

/** Lazy-load the highlighter (Shiki bundles are large, load on demand) */
export async function getHighlighter(): Promise<Highlighter> {
  if (!highlighterPromise) {
    highlighterPromise = createHighlighter({
      engine: createJavaScriptRegexEngine({ forgiving: true }),
      themes: ['github-dark', 'github-light'],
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
 * Highlight code with dual-theme support.
 * Returns HTML string with CSS variables for theme switching.
 *
 * Uses Shiki's `css-variables` theme approach so the same HTML
 * renders correctly in both dark and light themes.
 */
export async function highlightCode(code: string, language?: string): Promise<string> {
  try {
    const highlighter = await getHighlighter();
    const lang = await ensureLanguage(highlighter, language);

    return highlighter.codeToHtml(code, {
      lang: lang || 'text',
      themes: {
        dark: 'github-dark',
        light: 'github-light',
      },
      defaultColor: false,
      colorReplacements: COMMENT_COLOR_REPLACEMENTS,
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
      themes: {
        dark: 'github-dark',
        light: 'github-light',
      },
      defaultColor: false,
      colorReplacements: COMMENT_COLOR_REPLACEMENTS,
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
