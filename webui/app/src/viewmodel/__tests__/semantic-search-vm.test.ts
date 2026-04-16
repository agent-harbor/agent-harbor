/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Semantic Search ViewModel Tests
 *
 * Comprehensive test suite for the semantic search ViewModel covering:
 * - Helper functions: formatRelevanceScore, truncateSnippet, formatMatchType
 * - VM state transitions: idle -> searching -> results, idle -> searching -> error
 * - Mutators: setQuery, setResults, setError, setIndexStatus, clear
 * - Computed getters: formattedResults, statusText, indexStatusText
 * - Edge cases: empty results, null index status, empty query
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  SemanticSearchVM,
  formatRelevanceScore,
  truncateSnippet,
  formatMatchType,
} from '../semantic-search-vm';
import type { RankedResult, SemanticSearchStatusResponse } from '~/lib/api';

// =============================================================================
// Test Fixtures
// =============================================================================

function createResult(overrides?: Partial<RankedResult>): RankedResult {
  return {
    document: {
      id: 'doc-1',
      sourcePath: 'src/main.rs',
      docType: 'source',
      title: 'Main Entry Point',
      lastModified: '2026-04-01T00:00:00Z',
      tags: ['rust'],
    },
    score: 0.85,
    snippet: 'fn main() {\n    println!("Hello, world!");\n}',
    matchType: 'semantic',
    ...overrides,
  };
}

function createResults(count: number): RankedResult[] {
  return Array.from({ length: count }, (_, i) =>
    createResult({
      document: {
        id: `doc-${i}`,
        sourcePath: `src/file-${i}.rs`,
        docType: 'source',
        title: `File ${i}`,
        lastModified: '2026-04-01T00:00:00Z',
        tags: [],
      },
      score: 0.9 - i * 0.2,
      matchType: i % 2 === 0 ? 'semantic' : 'keyword',
    }),
  );
}

function createIndexStatus(
  overrides?: Partial<SemanticSearchStatusResponse>,
): SemanticSearchStatusResponse {
  return {
    exists: true,
    documentCount: 42,
    dbPath: '/workspace/.harbor/semantic.db',
    ...overrides,
  };
}

// =============================================================================
// Tests
// =============================================================================

describe('Semantic Search ViewModel Tests', () => {
  // ===========================================================================
  // Pure Helper Function Tests
  // ===========================================================================

  describe('formatRelevanceScore', () => {
    it('test_high_score: returns high for >= 0.7', () => {
      expect(formatRelevanceScore(0.7)).toBe('high');
      expect(formatRelevanceScore(0.85)).toBe('high');
      expect(formatRelevanceScore(1.0)).toBe('high');
    });

    it('test_medium_score: returns medium for >= 0.4 and < 0.7', () => {
      expect(formatRelevanceScore(0.4)).toBe('medium');
      expect(formatRelevanceScore(0.5)).toBe('medium');
      expect(formatRelevanceScore(0.69)).toBe('medium');
    });

    it('test_low_score: returns low for < 0.4', () => {
      expect(formatRelevanceScore(0.0)).toBe('low');
      expect(formatRelevanceScore(0.2)).toBe('low');
      expect(formatRelevanceScore(0.39)).toBe('low');
    });
  });

  describe('truncateSnippet', () => {
    it('test_short_snippet: returns unchanged if within limit', () => {
      expect(truncateSnippet('short text', 150)).toBe('short text');
    });

    it('test_long_snippet: truncates and adds ellipsis', () => {
      const long = 'a'.repeat(200);
      const result = truncateSnippet(long, 50);
      expect(result.length).toBeLessThanOrEqual(53); // 50 + '...'
      expect(result.endsWith('...')).toBe(true);
    });

    it('test_whitespace_normalization: normalizes whitespace', () => {
      expect(truncateSnippet('hello\n  world\t\there')).toBe('hello world here');
    });

    it('test_empty_snippet: handles empty string', () => {
      expect(truncateSnippet('')).toBe('');
    });

    it('test_default_max_len: uses 150 by default', () => {
      const exactly150 = 'x'.repeat(150);
      expect(truncateSnippet(exactly150)).toBe(exactly150);

      const over150 = 'x'.repeat(151);
      expect(truncateSnippet(over150).endsWith('...')).toBe(true);
    });
  });

  describe('formatMatchType', () => {
    it('test_keyword: formats keyword type', () => {
      expect(formatMatchType('keyword')).toBe('Keyword');
    });

    it('test_semantic: formats semantic type', () => {
      expect(formatMatchType('semantic')).toBe('Semantic');
    });

    it('test_hybrid: formats hybrid type', () => {
      expect(formatMatchType('hybrid')).toBe('Hybrid');
    });

    it('test_unknown: capitalizes unknown match type', () => {
      expect(formatMatchType('fuzzy')).toBe('Fuzzy');
    });
  });

  // ===========================================================================
  // ViewModel Class Tests
  // ===========================================================================

  describe('SemanticSearchVM', () => {
    describe('Initial State', () => {
      it('test_initial_state: starts in idle state with empty values', () => {
        const vm = new SemanticSearchVM();
        expect(vm.query).toBe('');
        expect(vm.status).toBe('idle');
        expect(vm.results).toEqual([]);
        expect(vm.error).toBe('');
        expect(vm.hasResults).toBe(false);
        expect(vm.resultCount).toBe(0);
        expect(vm.indexStatus).toBeNull();
      });
    });

    describe('setQuery', () => {
      it('test_set_query: updates the query string', () => {
        const vm = new SemanticSearchVM();
        vm.setQuery('search term');
        expect(vm.query).toBe('search term');
      });

      it('test_set_empty_query: resets state when query is cleared', () => {
        const vm = new SemanticSearchVM();
        vm.setQuery('search term');
        vm.setSearching();
        vm.setResults(createResults(3));
        expect(vm.status).toBe('results');

        vm.setQuery('');
        expect(vm.status).toBe('idle');
        expect(vm.results).toEqual([]);
        expect(vm.error).toBe('');
      });

      it('test_set_whitespace_query: resets state for whitespace-only query', () => {
        const vm = new SemanticSearchVM();
        vm.setResults(createResults(2));
        vm.setQuery('   ');
        expect(vm.status).toBe('idle');
      });
    });

    describe('State Transitions', () => {
      it('test_idle_to_searching_to_results: full success flow', () => {
        const vm = new SemanticSearchVM();
        expect(vm.status).toBe('idle');

        vm.setQuery('search');
        vm.setSearching();
        expect(vm.status).toBe('searching');

        const results = createResults(3);
        vm.setResults(results);
        expect(vm.status).toBe('results');
        expect(vm.hasResults).toBe(true);
        expect(vm.resultCount).toBe(3);
      });

      it('test_idle_to_searching_to_error: full error flow', () => {
        const vm = new SemanticSearchVM();
        expect(vm.status).toBe('idle');

        vm.setQuery('search');
        vm.setSearching();
        expect(vm.status).toBe('searching');

        vm.setError('Network error');
        expect(vm.status).toBe('error');
        expect(vm.error).toBe('Network error');
        expect(vm.results).toEqual([]);
      });

      it('test_results_to_searching: re-search clears error', () => {
        const vm = new SemanticSearchVM();
        vm.setError('some error');
        expect(vm.status).toBe('error');

        vm.setSearching();
        expect(vm.status).toBe('searching');
        expect(vm.error).toBe('');
      });
    });

    describe('setResults', () => {
      it('test_set_results: stores results and transitions to results status', () => {
        const vm = new SemanticSearchVM();
        const results = createResults(2);
        vm.setResults(results);
        expect(vm.results).toEqual(results);
        expect(vm.status).toBe('results');
        expect(vm.error).toBe('');
      });

      it('test_set_empty_results: handles empty results array', () => {
        const vm = new SemanticSearchVM();
        vm.setResults([]);
        expect(vm.status).toBe('results');
        expect(vm.hasResults).toBe(false);
        expect(vm.resultCount).toBe(0);
      });
    });

    describe('setError', () => {
      it('test_set_error: stores error and clears results', () => {
        const vm = new SemanticSearchVM();
        vm.setResults(createResults(2));
        vm.setError('API failed');
        expect(vm.error).toBe('API failed');
        expect(vm.status).toBe('error');
        expect(vm.results).toEqual([]);
      });
    });

    describe('setIndexStatus', () => {
      it('test_set_index_status: stores index status', () => {
        const vm = new SemanticSearchVM();
        const status = createIndexStatus();
        vm.setIndexStatus(status);
        expect(vm.indexStatus).toEqual(status);
      });

      it('test_set_null_index_status: handles null', () => {
        const vm = new SemanticSearchVM();
        vm.setIndexStatus(createIndexStatus());
        vm.setIndexStatus(null);
        expect(vm.indexStatus).toBeNull();
      });
    });

    describe('clear', () => {
      it('test_clear: resets all state to initial', () => {
        const vm = new SemanticSearchVM();
        vm.setQuery('query');
        vm.setSearching();
        vm.setResults(createResults(3));
        vm.setIndexStatus(createIndexStatus());

        vm.clear();
        expect(vm.query).toBe('');
        expect(vm.status).toBe('idle');
        expect(vm.results).toEqual([]);
        expect(vm.error).toBe('');
        // Note: clear does not reset index status (intentional)
      });
    });

    describe('formattedResults', () => {
      it('test_formatted_results: formats results for display', () => {
        const vm = new SemanticSearchVM();
        vm.setResults([createResult()]);
        const formatted = vm.formattedResults;
        expect(formatted).toHaveLength(1);
        expect(formatted[0]!.path).toBe('src/main.rs');
        expect(formatted[0]!.title).toBe('Main Entry Point');
        expect(formatted[0]!.relevance).toBe('high');
        expect(formatted[0]!.score).toBe(0.85);
        expect(formatted[0]!.matchType).toBe('Semantic');
        expect(formatted[0]!.docType).toBe('source');
      });

      it('test_formatted_results_no_title: handles missing title', () => {
        const vm = new SemanticSearchVM();
        vm.setResults([
          createResult({
            document: {
              id: 'doc-1',
              sourcePath: 'src/lib.rs',
              docType: 'source',
              title: '',
              lastModified: '2026-04-01T00:00:00Z',
              tags: [],
            },
          }),
        ]);
        const formatted = vm.formattedResults;
        expect(formatted[0]!.title).toBeUndefined();
      });

      it('test_formatted_results_snippet_truncation: truncates long snippets', () => {
        const vm = new SemanticSearchVM();
        vm.setResults([
          createResult({
            snippet: 'x'.repeat(200),
          }),
        ]);
        const formatted = vm.formattedResults;
        expect(formatted[0]!.snippetPreview.length).toBeLessThanOrEqual(153);
        expect(formatted[0]!.snippetPreview.endsWith('...')).toBe(true);
      });

      it('test_formatted_results_empty: returns empty array when no results', () => {
        const vm = new SemanticSearchVM();
        expect(vm.formattedResults).toEqual([]);
      });

      it('test_formatted_results_mixed_relevance: different relevance tiers', () => {
        const vm = new SemanticSearchVM();
        vm.setResults([
          createResult({ score: 0.9 }),
          createResult({ score: 0.5 }),
          createResult({ score: 0.2 }),
        ]);
        const formatted = vm.formattedResults;
        expect(formatted[0]!.relevance).toBe('high');
        expect(formatted[1]!.relevance).toBe('medium');
        expect(formatted[2]!.relevance).toBe('low');
      });
    });

    describe('statusText', () => {
      it('test_status_text_idle: shows type to search', () => {
        const vm = new SemanticSearchVM();
        expect(vm.statusText).toBe('Type to search');
      });

      it('test_status_text_searching: shows searching', () => {
        const vm = new SemanticSearchVM();
        vm.setSearching();
        expect(vm.statusText).toBe('Searching...');
      });

      it('test_status_text_results_plural: shows count with plural', () => {
        const vm = new SemanticSearchVM();
        vm.setResults(createResults(3));
        expect(vm.statusText).toBe('3 results');
      });

      it('test_status_text_results_singular: shows count with singular', () => {
        const vm = new SemanticSearchVM();
        vm.setResults([createResult()]);
        expect(vm.statusText).toBe('1 result');
      });

      it('test_status_text_no_results: shows no results found', () => {
        const vm = new SemanticSearchVM();
        vm.setResults([]);
        expect(vm.statusText).toBe('No results found');
      });

      it('test_status_text_error: shows error message', () => {
        const vm = new SemanticSearchVM();
        vm.setError('Connection refused');
        expect(vm.statusText).toBe('Error: Connection refused');
      });
    });

    describe('indexStatusText', () => {
      it('test_index_status_text_exists: shows document count', () => {
        const vm = new SemanticSearchVM();
        vm.setIndexStatus(createIndexStatus());
        expect(vm.indexStatusText).toBe('42 documents indexed');
      });

      it('test_index_status_text_single: shows singular document', () => {
        const vm = new SemanticSearchVM();
        vm.setIndexStatus(createIndexStatus({ documentCount: 1 }));
        expect(vm.indexStatusText).toBe('1 document indexed');
      });

      it('test_index_status_text_zero: shows zero documents', () => {
        const vm = new SemanticSearchVM();
        vm.setIndexStatus(createIndexStatus({ documentCount: 0 }));
        expect(vm.indexStatusText).toBe('0 documents indexed');
      });

      it('test_index_status_text_no_index: shows no index', () => {
        const vm = new SemanticSearchVM();
        vm.setIndexStatus(createIndexStatus({ exists: false }));
        expect(vm.indexStatusText).toBe('No index');
      });

      it('test_index_status_text_null: shows empty string', () => {
        const vm = new SemanticSearchVM();
        expect(vm.indexStatusText).toBe('');
      });

      it('test_index_status_text_undefined_count: shows 0 when count is undefined', () => {
        const vm = new SemanticSearchVM();
        vm.setIndexStatus({ exists: true, dbPath: '/tmp/db' });
        expect(vm.indexStatusText).toBe('0 documents indexed');
      });
    });
  });
});
