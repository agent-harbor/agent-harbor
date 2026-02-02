/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Repository Selector ViewModel Tests
 *
 * Comprehensive test suite for repository selection state logic covering:
 * - Enterprise mode: curated list from workspace configuration
 * - Local mode: auto-populated from previously used repositories
 * - Fuzzy search filtering (case-insensitive)
 * - Repository validation state transitions
 * - Recent repository tracking and persistence
 * - Edge cases (empty list, invalid URLs, special characters)
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (validation state to colors/text/icons) is handled by the
 * View layer. These tests only verify semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  RepositorySelectorVM,
  type RepositorySelectorConfig,
  type SelectorRepository,
  matchesSearchQuery,
  isValidRepositoryUrl,
  extractRepositoryName,
  addToRecentRepositories,
} from '../repository-selector-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a test repository with sensible defaults.
 */
function createTestRepository(overrides?: Partial<SelectorRepository>): SelectorRepository {
  return {
    id: 'test-repo-1',
    name: 'test-project',
    url: 'https://github.com/org/test-project.git',
    defaultBranch: 'main',
    ...overrides,
  };
}

/**
 * Creates a list of test repositories for filtering tests.
 */
function createTestRepositoryList(): SelectorRepository[] {
  return [
    {
      id: 'repo-1',
      name: 'agent-harbor',
      url: 'https://github.com/blocksense/agent-harbor.git',
      keywords: ['ai', 'agents', 'automation'],
      description: 'AI agent orchestration platform',
    },
    {
      id: 'repo-2',
      name: 'web-frontend',
      url: 'https://github.com/blocksense/web-frontend.git',
      keywords: ['react', 'typescript', 'ui'],
      description: 'Main web application frontend',
    },
    {
      id: 'repo-3',
      name: 'api-gateway',
      url: 'https://github.com/blocksense/api-gateway.git',
      keywords: ['rust', 'api', 'backend'],
      description: 'API gateway service',
    },
    {
      id: 'repo-4',
      name: 'data-pipeline',
      url: 'git@github.com:blocksense/data-pipeline.git',
      keywords: ['python', 'etl', 'data'],
    },
    {
      id: 'repo-5',
      name: 'mobile-app',
      url: 'https://gitlab.com/blocksense/mobile-app.git',
      description: 'Mobile application for iOS and Android',
    },
  ];
}

/** No-op callbacks for config construction. */
const noopCallbacks = {
  onSelectionChange: () => {},
  onValidationRequest: () => {},
};

/**
 * Creates a test config with sensible defaults.
 */
function createTestConfig(
  overrides?: Partial<RepositorySelectorConfig>,
): RepositorySelectorConfig {
  return {
    repositories: createTestRepositoryList(),
    mode: 'enterprise',
    recentRepositories: [],
    ...noopCallbacks,
    ...overrides,
  };
}

// =============================================================================
// Pure Helper Function Tests
// =============================================================================

describe('Repository Selector ViewModel Tests', () => {
  describe('matchesSearchQuery', () => {
    const repo = createTestRepository({
      name: 'my-project',
      url: 'https://github.com/org/my-project.git',
      keywords: ['typescript', 'webui'],
      description: 'A sample project for testing',
    });

    it('test_matches_empty_query: returns true for empty query', () => {
      expect(matchesSearchQuery(repo, '')).toBe(true);
    });

    it('test_matches_name_exact: matches exact name', () => {
      expect(matchesSearchQuery(repo, 'my-project')).toBe(true);
    });

    it('test_matches_name_partial: matches partial name', () => {
      expect(matchesSearchQuery(repo, 'proj')).toBe(true);
    });

    it('test_matches_name_case_insensitive: matches case-insensitively', () => {
      expect(matchesSearchQuery(repo, 'MY-PROJECT')).toBe(true);
      expect(matchesSearchQuery(repo, 'My-Project')).toBe(true);
    });

    it('test_matches_url: matches URL substring', () => {
      expect(matchesSearchQuery(repo, 'github.com')).toBe(true);
      expect(matchesSearchQuery(repo, 'org/my')).toBe(true);
    });

    it('test_matches_keyword: matches keyword', () => {
      expect(matchesSearchQuery(repo, 'typescript')).toBe(true);
      expect(matchesSearchQuery(repo, 'webui')).toBe(true);
    });

    it('test_matches_keyword_partial: matches partial keyword', () => {
      expect(matchesSearchQuery(repo, 'type')).toBe(true);
    });

    it('test_matches_description: matches description substring', () => {
      expect(matchesSearchQuery(repo, 'sample')).toBe(true);
      expect(matchesSearchQuery(repo, 'testing')).toBe(true);
    });

    it('test_no_match: returns false for non-matching query', () => {
      expect(matchesSearchQuery(repo, 'nonexistent')).toBe(false);
      expect(matchesSearchQuery(repo, 'xyz123')).toBe(false);
    });

    it('test_matches_without_optional_fields: works without keywords/description', () => {
      const simpleRepo = createTestRepository({
        keywords: undefined,
        description: undefined,
      });
      expect(matchesSearchQuery(simpleRepo, 'test')).toBe(true);
      expect(matchesSearchQuery(simpleRepo, 'random')).toBe(false);
    });
  });

  describe('isValidRepositoryUrl', () => {
    it('test_valid_https_url: accepts HTTPS URLs', () => {
      expect(isValidRepositoryUrl('https://github.com/org/repo.git')).toBe(true);
      expect(isValidRepositoryUrl('https://gitlab.com/user/project')).toBe(true);
      expect(isValidRepositoryUrl('https://bitbucket.org/team/repo.git')).toBe(true);
    });

    it('test_valid_http_url: accepts HTTP URLs', () => {
      expect(isValidRepositoryUrl('http://internal.example.com/repo.git')).toBe(true);
    });

    it('test_valid_ssh_url: accepts SSH URLs', () => {
      expect(isValidRepositoryUrl('git@github.com:org/repo.git')).toBe(true);
      expect(isValidRepositoryUrl('git@gitlab.com:user/project.git')).toBe(true);
    });

    it('test_valid_git_protocol: accepts Git protocol URLs', () => {
      expect(isValidRepositoryUrl('git://github.com/org/repo.git')).toBe(true);
    });

    it('test_invalid_empty: rejects empty string', () => {
      expect(isValidRepositoryUrl('')).toBe(false);
    });

    it('test_invalid_whitespace_only: rejects whitespace-only', () => {
      expect(isValidRepositoryUrl('   ')).toBe(false);
      expect(isValidRepositoryUrl('\t\n')).toBe(false);
    });

    it('test_invalid_plain_text: rejects plain text', () => {
      expect(isValidRepositoryUrl('just some text')).toBe(false);
      expect(isValidRepositoryUrl('org/repo')).toBe(false);
    });

    it('test_invalid_malformed: rejects malformed URLs', () => {
      expect(isValidRepositoryUrl('https://')).toBe(false);
      expect(isValidRepositoryUrl('git@')).toBe(false);
    });
  });

  describe('extractRepositoryName', () => {
    it('test_extract_from_https: extracts name from HTTPS URL', () => {
      expect(extractRepositoryName('https://github.com/org/my-repo.git')).toBe('my-repo');
      expect(extractRepositoryName('https://github.com/org/project')).toBe('project');
    });

    it('test_extract_from_ssh: extracts name from SSH URL', () => {
      expect(extractRepositoryName('git@github.com:org/my-repo.git')).toBe('my-repo');
      expect(extractRepositoryName('git@gitlab.com:user/project.git')).toBe('project');
    });

    it('test_extract_strips_git_suffix: strips .git suffix', () => {
      expect(extractRepositoryName('https://github.com/org/repo.git')).toBe('repo');
    });

    it('test_extract_handles_invalid: returns unknown for invalid URLs', () => {
      expect(extractRepositoryName('')).toBe('unknown');
      expect(extractRepositoryName('not-a-url')).toBe('unknown');
    });
  });

  describe('addToRecentRepositories', () => {
    const repo1 = createTestRepository({ id: 'repo-1', name: 'repo-one' });
    const repo2 = createTestRepository({ id: 'repo-2', name: 'repo-two' });
    const repo3 = createTestRepository({ id: 'repo-3', name: 'repo-three' });

    it('test_add_to_empty: adds to empty list', () => {
      const result = addToRecentRepositories([], repo1, 10);
      expect(result).toHaveLength(1);
      expect(result[0]).toEqual(repo1);
    });

    it('test_add_to_front: adds new repository at front', () => {
      const result = addToRecentRepositories([repo1], repo2, 10);
      expect(result).toHaveLength(2);
      expect(result[0]).toEqual(repo2);
      expect(result[1]).toEqual(repo1);
    });

    it('test_moves_existing_to_front: moves existing repository to front', () => {
      const result = addToRecentRepositories([repo1, repo2], repo1, 10);
      expect(result).toHaveLength(2);
      expect(result[0]).toEqual(repo1);
      expect(result[1]).toEqual(repo2);
    });

    it('test_respects_max_count: trims to max count', () => {
      const result = addToRecentRepositories([repo1, repo2], repo3, 2);
      expect(result).toHaveLength(2);
      expect(result[0]).toEqual(repo3);
      expect(result[1]).toEqual(repo1);
      // repo2 was trimmed
    });

    it('test_max_count_one: handles max count of 1', () => {
      const result = addToRecentRepositories([repo1, repo2], repo3, 1);
      expect(result).toHaveLength(1);
      expect(result[0]).toEqual(repo3);
    });
  });

  // ===========================================================================
  // ViewModel Mode Tests
  // ===========================================================================

  describe('Mode Management', () => {
    it('test_initial_mode_enterprise: starts in enterprise mode', () => {
      const vm = new RepositorySelectorVM(createTestConfig({ mode: 'enterprise' }));
      expect(vm.mode).toBe('enterprise');
    });

    it('test_initial_mode_local: starts in local mode', () => {
      const vm = new RepositorySelectorVM(createTestConfig({ mode: 'local' }));
      expect(vm.mode).toBe('local');
    });

    it('test_set_mode: changes mode', () => {
      const vm = new RepositorySelectorVM(createTestConfig({ mode: 'enterprise' }));
      vm.setMode('local');
      expect(vm.mode).toBe('local');
    });

    it('test_mode_change_clears_selection: clears selection when mode changes', () => {
      const vm = new RepositorySelectorVM(createTestConfig({ mode: 'enterprise' }));
      const repo = createTestRepository();
      vm.selectRepository(repo);
      expect(vm.selectedRepository).toEqual(repo);

      vm.setMode('local');
      expect(vm.selectedRepository).toBeNull();
    });

    it('test_mode_change_clears_validation: resets validation state on mode change', () => {
      const vm = new RepositorySelectorVM(createTestConfig({ mode: 'enterprise' }));
      vm.selectRepository(createTestRepository());
      vm.setValidationState('valid');

      vm.setMode('local');
      expect(vm.validationState).toBe('idle');
      expect(vm.validationError).toBeNull();
    });
  });

  // ===========================================================================
  // Enterprise Mode Tests
  // ===========================================================================

  describe('Enterprise Mode', () => {
    it('test_enterprise_shows_curated_list: uses curated repository list', () => {
      const curated = createTestRepositoryList().slice(0, 2);
      const vm = new RepositorySelectorVM(
        createTestConfig({
          mode: 'enterprise',
          repositories: curated,
        }),
      );
      expect(vm.repositories).toHaveLength(2);
      expect(vm.repositories).toEqual(curated);
    });

    it('test_enterprise_empty_list: handles empty curated list', () => {
      const vm = new RepositorySelectorVM(
        createTestConfig({
          mode: 'enterprise',
          repositories: [],
        }),
      );
      expect(vm.repositories).toHaveLength(0);
      expect(vm.isRepositoryListEmpty).toBe(true);
      expect(vm.emptyStateMessage).toBe(
        'No repositories configured. Contact your administrator.',
      );
    });

    it('test_enterprise_set_repositories: updates repository list', () => {
      const vm = new RepositorySelectorVM(createTestConfig({ mode: 'enterprise' }));
      const newRepos = [createTestRepository({ id: 'new-1' })];
      vm.setRepositories(newRepos);
      expect(vm.repositories).toEqual(newRepos);
    });
  });

  // ===========================================================================
  // Local Mode Tests
  // ===========================================================================

  describe('Local Mode', () => {
    it('test_local_uses_recent_when_empty: falls back to recent repositories', () => {
      const recentRepos = [createTestRepository({ id: 'recent-1', name: 'recent-repo' })];
      const vm = new RepositorySelectorVM(
        createTestConfig({
          mode: 'local',
          repositories: [],
          recentRepositories: recentRepos,
        }),
      );
      expect(vm.repositories).toEqual(recentRepos);
    });

    it('test_local_uses_main_list_when_populated: prefers main list over recent', () => {
      const mainRepos = createTestRepositoryList();
      const recentRepos = [createTestRepository({ id: 'recent-1' })];
      const vm = new RepositorySelectorVM(
        createTestConfig({
          mode: 'local',
          repositories: mainRepos,
          recentRepositories: recentRepos,
        }),
      );
      expect(vm.repositories).toEqual(mainRepos);
    });

    it('test_local_empty_state: shows appropriate message when no history', () => {
      const vm = new RepositorySelectorVM(
        createTestConfig({
          mode: 'local',
          repositories: [],
          recentRepositories: [],
        }),
      );
      expect(vm.isRepositoryListEmpty).toBe(true);
      expect(vm.emptyStateMessage).toBe(
        'No recent repositories. Enter a repository URL to get started.',
      );
    });

    it('test_local_selection_adds_to_recent: adds selected repo to recent list', () => {
      const vm = new RepositorySelectorVM(
        createTestConfig({
          mode: 'local',
          recentRepositories: [],
        }),
      );

      const repo = createTestRepository();
      vm.selectRepository(repo);

      expect(vm.recentRepositories).toHaveLength(1);
      expect(vm.recentRepositories[0]).toEqual(repo);
    });

    it('test_local_recent_order: maintains most-recent-first order', () => {
      const vm = new RepositorySelectorVM(
        createTestConfig({
          mode: 'local',
          recentRepositories: [],
        }),
      );

      const repo1 = createTestRepository({ id: 'r1', name: 'repo-1' });
      const repo2 = createTestRepository({ id: 'r2', name: 'repo-2' });

      vm.selectRepository(repo1);
      vm.selectRepository(repo2);

      expect(vm.recentRepositories[0]).toEqual(repo2);
      expect(vm.recentRepositories[1]).toEqual(repo1);
    });
  });

  // ===========================================================================
  // Fuzzy Search Filtering Tests
  // ===========================================================================

  describe('Fuzzy Search Filtering', () => {
    it('test_filter_empty_query: returns all repos for empty query', () => {
      const repos = createTestRepositoryList();
      const vm = new RepositorySelectorVM(createTestConfig({ repositories: repos }));
      expect(vm.filteredRepositories).toHaveLength(repos.length);
    });

    it('test_filter_by_name: filters by repository name', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('harbor');
      expect(vm.filteredRepositories).toHaveLength(1);
      expect(vm.filteredRepositories[0]!.name).toBe('agent-harbor');
    });

    it('test_filter_case_insensitive: performs case-insensitive matching', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('HARBOR');
      expect(vm.filteredRepositories).toHaveLength(1);

      vm.updateFilterQuery('Harbor');
      expect(vm.filteredRepositories).toHaveLength(1);
    });

    it('test_filter_by_keyword: filters by keyword', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('rust');
      expect(vm.filteredRepositories).toHaveLength(1);
      expect(vm.filteredRepositories[0]!.name).toBe('api-gateway');
    });

    it('test_filter_by_description: filters by description', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('orchestration');
      expect(vm.filteredRepositories).toHaveLength(1);
      expect(vm.filteredRepositories[0]!.name).toBe('agent-harbor');
    });

    it('test_filter_by_url: filters by URL substring', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('gitlab');
      expect(vm.filteredRepositories).toHaveLength(1);
      expect(vm.filteredRepositories[0]!.name).toBe('mobile-app');
    });

    it('test_filter_multiple_matches: returns all matching repos', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('blocksense');
      // All repos with blocksense in URL
      expect(vm.filteredRepositories.length).toBeGreaterThan(1);
    });

    it('test_filter_no_results: returns empty for non-matching query', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('nonexistent123xyz');
      expect(vm.filteredRepositories).toHaveLength(0);
      expect(vm.isFilterResultEmpty).toBe(true);
    });

    it('test_filter_empty_state_message: shows appropriate message', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('nonexistent');
      expect(vm.emptyStateMessage).toBe('No repositories matching "nonexistent"');
    });

    it('test_filter_query_trimmed: trims whitespace from query', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('  harbor  ');
      expect(vm.filterQuery).toBe('harbor');
      expect(vm.filteredRepositories).toHaveLength(1);
    });

    it('test_filter_special_characters: handles special characters in query', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('web-frontend');
      expect(vm.filteredRepositories).toHaveLength(1);
      expect(vm.filteredRepositories[0]!.name).toBe('web-frontend');
    });
  });

  // ===========================================================================
  // Selection Tests
  // ===========================================================================

  describe('Repository Selection', () => {
    it('test_select_repository: selects a repository', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      const repo = createTestRepository();
      vm.selectRepository(repo);
      expect(vm.selectedRepository).toEqual(repo);
    });

    it('test_select_null: clears selection', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.selectRepository(createTestRepository());
      vm.selectRepository(null);
      expect(vm.selectedRepository).toBeNull();
    });

    it('test_selection_callback: calls onSelectionChange callback', () => {
      const onSelectionChange = vi.fn();
      const vm = new RepositorySelectorVM(
        createTestConfig({ onSelectionChange }),
      );
      const repo = createTestRepository();

      vm.selectRepository(repo);
      expect(onSelectionChange).toHaveBeenCalledWith(repo);

      vm.selectRepository(null);
      expect(onSelectionChange).toHaveBeenCalledWith(null);
    });

    it('test_selection_triggers_validation: calls onValidationRequest', () => {
      const onValidationRequest = vi.fn();
      const vm = new RepositorySelectorVM(
        createTestConfig({ onValidationRequest }),
      );
      const repo = createTestRepository();

      vm.selectRepository(repo);
      expect(onValidationRequest).toHaveBeenCalledWith(repo);
    });

    it('test_selection_resets_validation: resets validation state', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.selectRepository(createTestRepository());
      vm.setValidationState('valid');

      const newRepo = createTestRepository({ id: 'new-repo' });
      vm.selectRepository(newRepo);

      expect(vm.validationState).toBe('idle');
      expect(vm.validationError).toBeNull();
    });

    it('test_select_by_url_valid: selects by valid URL', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      const result = vm.selectByUrl('https://github.com/new/repo.git');

      expect(result).toBe(true);
      expect(vm.selectedRepository).not.toBeNull();
      expect(vm.selectedRepository?.url).toBe('https://github.com/new/repo.git');
      expect(vm.selectedRepository?.name).toBe('repo');
    });

    it('test_select_by_url_existing: selects existing repository by URL', () => {
      const repos = createTestRepositoryList();
      const vm = new RepositorySelectorVM(createTestConfig({ repositories: repos }));

      const result = vm.selectByUrl('https://github.com/blocksense/agent-harbor.git');
      expect(result).toBe(true);
      expect(vm.selectedRepository?.id).toBe('repo-1');
    });

    it('test_select_by_url_invalid: rejects invalid URL', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      const result = vm.selectByUrl('not-a-valid-url');

      expect(result).toBe(false);
      expect(vm.selectedRepository).toBeNull();
    });
  });

  // ===========================================================================
  // Validation State Tests
  // ===========================================================================

  describe('Repository Validation', () => {
    it('test_initial_validation_state: starts in idle state', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      expect(vm.validationState).toBe('idle');
      expect(vm.validationError).toBeNull();
    });

    it('test_set_validation_validating: transitions to validating', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.selectRepository(createTestRepository());
      vm.setValidationState('validating');

      expect(vm.validationState).toBe('validating');
      expect(vm.isValidating).toBe(true);
    });

    it('test_set_validation_valid: transitions to valid', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.selectRepository(createTestRepository());
      vm.setValidationState('valid');

      expect(vm.validationState).toBe('valid');
      expect(vm.validationError).toBeNull();
      expect(vm.isSelectionValid).toBe(true);
    });

    it('test_set_validation_invalid: transitions to invalid with error', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.selectRepository(createTestRepository());
      vm.setValidationState('invalid', 'Connection timed out');

      expect(vm.validationState).toBe('invalid');
      expect(vm.validationError).toBe('Connection timed out');
      expect(vm.isSelectionValid).toBe(false);
    });

    it('test_validation_invalid_default_error: uses default error message', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.selectRepository(createTestRepository());
      vm.setValidationState('invalid');

      expect(vm.validationError).toBe('Repository is not reachable');
    });

    it('test_validation_state_cycle: handles full validation cycle', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.selectRepository(createTestRepository());

      // Start validation
      vm.setValidationState('validating');
      expect(vm.isValidating).toBe(true);
      expect(vm.isSelectionValid).toBe(false);

      // Complete with success
      vm.setValidationState('valid');
      expect(vm.isValidating).toBe(false);
      expect(vm.isSelectionValid).toBe(true);
    });

    it('test_is_selection_valid_no_selection: returns false with no selection', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      expect(vm.isSelectionValid).toBe(false);
    });

    it('test_is_selection_valid_idle: returns true for idle state with selection', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.selectRepository(createTestRepository());
      // idle state - validation not required
      expect(vm.isSelectionValid).toBe(true);
    });

    it('test_clear_selection_clears_validation: resets validation on deselect', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.selectRepository(createTestRepository());
      vm.setValidationState('invalid', 'Some error');

      vm.selectRepository(null);

      expect(vm.validationState).toBe('idle');
      expect(vm.validationError).toBeNull();
    });
  });

  // ===========================================================================
  // Recent Repositories Tests
  // ===========================================================================

  describe('Recent Repositories', () => {
    it('test_initial_recent_repos: initializes from config', () => {
      const recentRepos = [createTestRepository({ id: 'r1' }), createTestRepository({ id: 'r2' })];
      const vm = new RepositorySelectorVM(
        createTestConfig({ recentRepositories: recentRepos }),
      );
      expect(vm.recentRepositories).toHaveLength(2);
    });

    it('test_selection_adds_to_recent: adds selected repo to recent', () => {
      const vm = new RepositorySelectorVM(createTestConfig({ recentRepositories: [] }));
      const repo = createTestRepository();

      vm.selectRepository(repo);
      expect(vm.recentRepositories).toContainEqual(repo);
    });

    it('test_recent_max_limit: respects max recent limit', () => {
      const vm = new RepositorySelectorVM(
        createTestConfig({
          recentRepositories: [],
          maxRecentRepositories: 3,
        }),
      );

      for (let i = 0; i < 5; i++) {
        vm.selectRepository(createTestRepository({ id: `repo-${i}` }));
      }

      expect(vm.recentRepositories).toHaveLength(3);
      // Most recent should be at front
      expect(vm.recentRepositories[0]!.id).toBe('repo-4');
    });

    it('test_recent_default_limit: uses default limit of 10', () => {
      const vm = new RepositorySelectorVM(createTestConfig({ recentRepositories: [] }));

      for (let i = 0; i < 15; i++) {
        vm.selectRepository(createTestRepository({ id: `repo-${i}` }));
      }

      expect(vm.recentRepositories).toHaveLength(10);
    });

    it('test_clear_recent: clears recent repositories', () => {
      const vm = new RepositorySelectorVM(
        createTestConfig({
          recentRepositories: [createTestRepository()],
        }),
      );

      vm.clearRecentRepositories();
      expect(vm.recentRepositories).toHaveLength(0);
    });

    it('test_remove_from_recent: removes specific repository', () => {
      const repo1 = createTestRepository({ id: 'r1' });
      const repo2 = createTestRepository({ id: 'r2' });
      const vm = new RepositorySelectorVM(
        createTestConfig({
          recentRepositories: [repo1, repo2],
        }),
      );

      vm.removeFromRecent('r1');
      expect(vm.recentRepositories).toHaveLength(1);
      expect(vm.recentRepositories[0]!.id).toBe('r2');
    });

    it('test_reselecting_moves_to_front: moves re-selected repo to front', () => {
      const repo1 = createTestRepository({ id: 'r1' });
      const repo2 = createTestRepository({ id: 'r2' });
      const vm = new RepositorySelectorVM(
        createTestConfig({
          recentRepositories: [repo1, repo2],
        }),
      );

      vm.selectRepository(repo2);
      expect(vm.recentRepositories[0]!.id).toBe('r2');
    });
  });

  // ===========================================================================
  // Computed Property Tests
  // ===========================================================================

  describe('Computed Properties', () => {
    it('test_has_repositories_true: returns true when repos exist', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      expect(vm.hasRepositories).toBe(true);
    });

    it('test_has_repositories_false: returns false when empty', () => {
      const vm = new RepositorySelectorVM(
        createTestConfig({ repositories: [] }),
      );
      expect(vm.hasRepositories).toBe(false);
    });

    it('test_has_repositories_filtered: reflects filtered state', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('nonexistent');
      expect(vm.hasRepositories).toBe(false);
    });

    it('test_is_repository_list_empty: checks base list', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      expect(vm.isRepositoryListEmpty).toBe(false);

      vm.setRepositories([]);
      expect(vm.isRepositoryListEmpty).toBe(true);
    });

    it('test_is_filter_result_empty: distinguishes from empty list', () => {
      const vm = new RepositorySelectorVM(createTestConfig());

      // Not filtering yet
      expect(vm.isFilterResultEmpty).toBe(false);

      // Filter with no results
      vm.updateFilterQuery('nonexistent');
      expect(vm.isFilterResultEmpty).toBe(true);

      // Clear filter
      vm.updateFilterQuery('');
      expect(vm.isFilterResultEmpty).toBe(false);
    });
  });

  // ===========================================================================
  // Edge Cases
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_empty_list_enterprise: handles empty enterprise list', () => {
      const vm = new RepositorySelectorVM(
        createTestConfig({
          mode: 'enterprise',
          repositories: [],
        }),
      );

      expect(vm.repositories).toHaveLength(0);
      expect(vm.isRepositoryListEmpty).toBe(true);
      expect(vm.emptyStateMessage).toContain('No repositories configured');
    });

    it('test_empty_list_local: handles empty local list', () => {
      const vm = new RepositorySelectorVM(
        createTestConfig({
          mode: 'local',
          repositories: [],
          recentRepositories: [],
        }),
      );

      expect(vm.repositories).toHaveLength(0);
      expect(vm.emptyStateMessage).toContain('No recent repositories');
    });

    it('test_special_characters_in_url: handles special characters', () => {
      const repo = createTestRepository({
        url: 'https://github.com/org/my-repo_v2.0.git',
      });
      const vm = new RepositorySelectorVM(
        createTestConfig({
          repositories: [repo],
        }),
      );

      vm.updateFilterQuery('v2.0');
      expect(vm.filteredRepositories).toHaveLength(1);
    });

    it('test_unicode_in_name: handles unicode characters', () => {
      const repo = createTestRepository({
        name: 'proyecto-espanol',
        description: 'Proyecto de prueba',
      });
      const vm = new RepositorySelectorVM(
        createTestConfig({
          repositories: [repo],
        }),
      );

      vm.updateFilterQuery('espanol');
      expect(vm.filteredRepositories).toHaveLength(1);
    });

    it('test_very_long_url: handles very long URLs', () => {
      const longPath = 'a'.repeat(200);
      const url = `https://github.com/org/${longPath}.git`;
      const result = isValidRepositoryUrl(url);
      expect(result).toBe(true);
    });

    it('test_null_validation_callback: works without validation callback', () => {
      const vm = new RepositorySelectorVM(
        createTestConfig({
          onValidationRequest: undefined,
        }),
      );

      // Should not throw
      expect(() => vm.selectRepository(createTestRepository())).not.toThrow();
    });

    it('test_rapid_selection_changes: handles rapid selection changes', () => {
      const onSelectionChange = vi.fn();
      const vm = new RepositorySelectorVM(
        createTestConfig({ onSelectionChange }),
      );

      const repos = createTestRepositoryList();
      repos.forEach(repo => vm.selectRepository(repo));

      expect(onSelectionChange).toHaveBeenCalledTimes(repos.length);
      expect(vm.selectedRepository).toEqual(repos[repos.length - 1]);
    });

    it('test_filter_then_select: selection works after filtering', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      vm.updateFilterQuery('harbor');

      const filtered = vm.filteredRepositories;
      expect(filtered).toHaveLength(1);

      vm.selectRepository(filtered[0]!);
      expect(vm.selectedRepository).toEqual(filtered[0]);
    });

    it('test_select_by_url_ssh_format: handles SSH URL format', () => {
      const vm = new RepositorySelectorVM(createTestConfig());
      const result = vm.selectByUrl('git@github.com:org/repo.git');

      expect(result).toBe(true);
      expect(vm.selectedRepository?.name).toBe('repo');
    });
  });
});
