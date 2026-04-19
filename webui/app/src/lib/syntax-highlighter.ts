/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Syntax highlighting service using Shiki.
 *
 * Provides theme-aware code highlighting that works with both
 * dark (Neon Cyan) and light (Figma Clean) themes.
 *
 * Uses Shiki's dual-theme support to generate HTML with CSS variables,
 * so theme switching works without re-highlighting.
 */

import { createHighlighter, type Highlighter, type BundledLanguage } from 'shiki';

let highlighterPromise: Promise<Highlighter> | null = null;

/** Lazy-load the highlighter (Shiki bundles are large, load on demand) */
export async function getHighlighter(): Promise<Highlighter> {
  if (!highlighterPromise) {
    highlighterPromise = createHighlighter({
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

    // Normalize language name
    const lang = normalizeLanguage(language);

    // Check if language is loaded, load on demand if not
    const loadedLangs = highlighter.getLoadedLanguages();
    if (lang && !loadedLangs.includes(lang as BundledLanguage)) {
      try {
        await highlighter.loadLanguage(lang as BundledLanguage);
      } catch {
        // Language not supported by Shiki, fall back to plain text
        return escapeHtml(code);
      }
    }

    return highlighter.codeToHtml(code, {
      lang: lang || 'text',
      themes: {
        dark: 'github-dark',
        light: 'github-light',
      },
      // This generates CSS variables like --shiki-dark and --shiki-light
      // that we can map to our theme system
      defaultColor: false,
    });
  } catch {
    // Fallback to plain text on any error
    return escapeHtml(code);
  }
}

function normalizeLanguage(lang?: string): string | undefined {
  if (!lang) return undefined;
  const lower = lang.toLowerCase().trim();
  // Map common aliases
  const aliases: Record<string, string> = {
    ts: 'typescript',
    js: 'javascript',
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

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;');
}
