/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const SOURCE_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const SOURCE_EXTENSIONS = ['.ts', '.tsx'] as const;

function listSourceFiles(dir: string): string[] {
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap(entry => {
    const fullPath = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === '__tests__') return [];
      return listSourceFiles(fullPath);
    }
    return SOURCE_EXTENSIONS.some(ext => entry.name.endsWith(ext)) ? [fullPath] : [];
  });
}

function resolveImport(fromFile: string, specifier: string): string | null {
  if (!specifier.startsWith('.')) return null;

  const basePath = path.resolve(path.dirname(fromFile), specifier);
  const candidates = [
    ...SOURCE_EXTENSIONS.map(ext => `${basePath}${ext}`),
    ...SOURCE_EXTENSIONS.map(ext => path.join(basePath, `index${ext}`)),
  ];

  return candidates.find(candidate => fs.existsSync(candidate)) ?? null;
}

function importsFor(filePath: string): string[] {
  const source = fs.readFileSync(filePath, 'utf8');
  const importPattern =
    /(?:import|export)\s+(?:type\s+)?(?:[^'"()]*?\s+from\s+)?['"]([^'"]+)['"]|import\(\s*['"]([^'"]+)['"]\s*\)/g;

  return Array.from(source.matchAll(importPattern))
    .map(match => match[1] ?? match[2])
    .filter((specifier): specifier is string => specifier !== undefined)
    .map(specifier => resolveImport(filePath, specifier))
    .filter((resolved): resolved is string => resolved !== null)
    .map(resolved => path.relative(SOURCE_ROOT, resolved).replaceAll(path.sep, '/'));
}

function findCycles(graph: Map<string, string[]>): string[][] {
  const cycles: string[][] = [];
  const visiting = new Set<string>();
  const visited = new Set<string>();
  const stack: string[] = [];

  function visit(node: string) {
    if (visiting.has(node)) {
      const start = stack.indexOf(node);
      cycles.push([...stack.slice(start), node]);
      return;
    }
    if (visited.has(node)) return;

    visiting.add(node);
    stack.push(node);

    for (const next of graph.get(node) ?? []) {
      visit(next);
    }

    stack.pop();
    visiting.delete(node);
    visited.add(node);
  }

  for (const node of graph.keys()) {
    visit(node);
  }

  return cycles;
}

describe('webui shared import graph', () => {
  it('vitest_no_circular_imports', () => {
    const files = listSourceFiles(SOURCE_ROOT);
    const graph = new Map(
      files.map(file => [
        path.relative(SOURCE_ROOT, file).replaceAll(path.sep, '/'),
        importsFor(file),
      ]),
    );

    expect(findCycles(graph)).toEqual([]);
  });
});
