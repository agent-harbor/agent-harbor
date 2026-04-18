/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AGENTS.md discovery and @ah-guides frontmatter parsing.
 *
 * Walks parent directories to find AGENTS.md policy files and extracts
 * guide references from source file header comments.
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';

/**
 * Walk parent directories from `filePath` up to `workspaceRoot`, collecting
 * AGENTS.md files found along the way. Returns paths in order from most
 * specific (closest to file) to most general (workspace root).
 */
export async function findAgentsMdFiles(
  filePath: string,
  workspaceRoot: string,
): Promise<string[]> {
  const results: string[] = [];
  const resolvedFile = path.resolve(filePath);
  const resolvedRoot = path.resolve(workspaceRoot);

  let dir = path.dirname(resolvedFile);
  while (dir.startsWith(resolvedRoot) || dir === resolvedRoot) {
    const agentsMd = path.join(dir, 'AGENTS.md');
    try {
      await fs.access(agentsMd);
      results.push(agentsMd);
    } catch {
      // No AGENTS.md in this directory
    }
    const parent = path.dirname(dir);
    if (parent === dir) break; // reached filesystem root
    dir = parent;
  }

  return results;
}

/** Parsed references from a source file's header comment. */
export interface FileReferences {
  /** Development guides — practical how-to documents for working in this area */
  devGuides: string[];
  /** Specifications — formal definitions of behavior, APIs, and contracts */
  specs: string[];
}

/**
 * Extract @ah-dev-guide and @ah-spec references from a source file's header comment.
 * Supports all major programming languages' block comment syntax.
 */
export function extractGuideReferences(fileContent: string, filePath: string): FileReferences {
  const ext = path.extname(filePath).toLowerCase();
  let headerComment = '';

  // Extract the first block comment based on language
  if (
    [
      '.js',
      '.ts',
      '.tsx',
      '.jsx',
      '.java',
      '.c',
      '.cpp',
      '.h',
      '.hpp',
      '.cs',
      '.go',
      '.swift',
      '.kt',
      '.kts',
      '.scala',
      '.rs',
    ].includes(ext)
  ) {
    // C-style: /* ... */ or /** ... */
    const match = fileContent.match(/^[\s\n]*\/\*\*?\s*\n?([\s\S]*?)\*\//);
    if (match) headerComment = match[1] ?? '';
    // Also check Rust doc comments: //! ...
    if (!headerComment && ['.rs'].includes(ext)) {
      const rustMatch = fileContent.match(/^((?:\/\/!.*\n)+)/);
      if (rustMatch) headerComment = rustMatch[1]?.replace(/\/\/!\s?/g, '') ?? '';
    }
  } else if (['.py', '.pyw'].includes(ext)) {
    // Python: """ ... """ or ''' ... '''
    const match = fileContent.match(/^[\s\n]*(?:"""|''')([\s\S]*?)(?:"""|''')/);
    if (match) headerComment = match[1] ?? '';
  } else if (['.rb'].includes(ext)) {
    // Ruby: =begin ... =end
    const match = fileContent.match(/^[\s\n]*=begin\s*\n([\s\S]*?)=end/);
    if (match) headerComment = match[1] ?? '';
    // Also check # comments
    if (!headerComment) {
      const hashMatch = fileContent.match(/^((?:#.*\n)+)/);
      if (hashMatch) headerComment = hashMatch[1]?.replace(/#\s?/g, '') ?? '';
    }
  } else if (['.sh', '.bash', '.zsh', '.fish', '.yaml', '.yml', '.toml'].includes(ext)) {
    // Shell/YAML/TOML: # ... lines at top
    const match = fileContent.match(/^(?:#!.*\n)?((?:#.*\n)+)/);
    if (match) headerComment = match[1]?.replace(/#\s?/g, '') ?? '';
  } else if (['.html', '.xml', '.svg', '.vue'].includes(ext)) {
    // HTML/XML: <!-- ... -->
    const match = fileContent.match(/^[\s\n]*<!--([\s\S]*?)-->/);
    if (match) headerComment = match[1] ?? '';
  } else if (['.lua'].includes(ext)) {
    // Lua: --[[ ... ]]
    const match = fileContent.match(/^[\s\n]*--\[\[([\s\S]*?)\]\]/);
    if (match) headerComment = match[1] ?? '';
  } else if (['.hs', '.lhs'].includes(ext)) {
    // Haskell: {- ... -}
    const match = fileContent.match(/^[\s\n]*\{-([\s\S]*?)-\}/);
    if (match) headerComment = match[1] ?? '';
  } else if (['.erl', '.ex', '.exs'].includes(ext)) {
    // Erlang/Elixir: %% or # comments
    const match = fileContent.match(/^((?:[%#].*\n)+)/);
    if (match) headerComment = match[1]?.replace(/[%#]\s?/g, '') ?? '';
  } else if (['.sql'].includes(ext)) {
    // SQL: -- comments
    const match = fileContent.match(/^((?:--.*\n)+)/);
    if (match) headerComment = match[1]?.replace(/--\s?/g, '') ?? '';
  } else if (['.lisp', '.cl', '.clj', '.cljs'].includes(ext)) {
    // Lisp/Clojure: ;; comments
    const match = fileContent.match(/^((?:;.*\n)+)/);
    if (match) headerComment = match[1]?.replace(/;+\s?/g, '') ?? '';
  }

  // Extract @ah-dev-guide and @ah-spec references
  const devGuides: string[] = [];
  const specs: string[] = [];

  const devGuidePattern = /@ah-dev-guide\s+(.+)/g;
  let m;
  while ((m = devGuidePattern.exec(headerComment)) !== null) {
    const refs = (m[1] ?? '')
      .split(',')
      .map(s => s.trim())
      .filter(Boolean);
    devGuides.push(...refs);
  }

  const specPattern = /@ah-spec\s+(.+)/g;
  while ((m = specPattern.exec(headerComment)) !== null) {
    const refs = (m[1] ?? '')
      .split(',')
      .map(s => s.trim())
      .filter(Boolean);
    specs.push(...refs);
  }

  return { devGuides, specs };
}
