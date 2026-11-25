/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the repository/branch catalog that backs the draft card's
 * repository and branch selectors.
 *
 * Covers the behaviour `specs/WebUI-PRD.md` §"Branch Selector Details"
 * mandates — "Live autocomplete from git repository" and "Branch caching:
 * Per-repository branch cache with debounce refresh" — plus the failure and
 * empty-state paths.
 */

import { createRoot } from 'solid-js';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import {
  canonicalRepositoryUrl,
  createRepositoryCatalog,
  type RepositoryCatalog,
  type RepositoryCatalogClient,
  type RepositoryCatalogTimers,
} from '@agent-harbor/webui-shared/state/repository-catalog';

/** Repository fixture in the exact shape `GET /api/v1/repos` serves. */
const repositoryFixture = (
  overrides: Partial<{
    id: string;
    displayName: string;
    scmProvider: string;
    remoteUrl: string;
    defaultBranch: string;
    lastUsedAt: string;
  }> = {},
) => {
  const remoteUrl = overrides.remoteUrl ?? 'https://github.com/org/alpha';
  const displayName = overrides.displayName ?? 'org/alpha';
  const defaultBranch = overrides.defaultBranch ?? 'main';
  return {
    id: overrides.id ?? 'repo-alpha',
    name: displayName,
    branch: defaultBranch,
    url: remoteUrl,
    displayName,
    scmProvider: overrides.scmProvider ?? 'github',
    remoteUrl,
    defaultBranch,
    ...(overrides.lastUsedAt ? { lastUsedAt: overrides.lastUsedAt } : {}),
  };
};

/**
 * Deterministic timer seam. `flush()` runs every timer whose window has been
 * "reached", so the debounce is exercised explicitly instead of slept through.
 */
function createManualTimers(): RepositoryCatalogTimers & {
  flush: () => void;
  pending: () => number;
} {
  let nextHandle = 1;
  const scheduled = new Map<number, () => void>();
  return {
    setTimeout(handler) {
      const handle = nextHandle++;
      scheduled.set(handle, handler);
      return handle;
    },
    clearTimeout(handle) {
      scheduled.delete(handle as number);
    },
    flush() {
      const due = [...scheduled.entries()];
      scheduled.clear();
      for (const [, handler] of due) {
        handler();
      }
    },
    pending() {
      return scheduled.size;
    },
  };
}

type Harness = {
  catalog: RepositoryCatalog;
  timers: ReturnType<typeof createManualTimers>;
  client: {
    listRepositories: ReturnType<typeof vi.fn>;
    listRepositoryBranches: ReturnType<typeof vi.fn>;
  };
  dispose: () => void;
};

function mountCatalog(client: RepositoryCatalogClient, onError = vi.fn()): Harness {
  const timers = createManualTimers();
  let catalog!: RepositoryCatalog;
  let dispose!: () => void;
  createRoot(disposeRoot => {
    dispose = disposeRoot;
    catalog = createRepositoryCatalog({ client, timers, onError });
  });
  return {
    catalog,
    timers,
    client: client as Harness['client'],
    dispose,
  };
}

/** Lets the eagerly-issued `GET /repos` promise settle. */
const settle = () => new Promise(resolve => setTimeout(resolve, 0));

describe('canonicalRepositoryUrl', () => {
  it('reconciles the spellings the draft and the server can disagree on', () => {
    const canonical = canonicalRepositoryUrl('https://github.com/Org/Repo');
    expect(canonicalRepositoryUrl('https://github.com/Org/Repo.git')).toBe(canonical);
    expect(canonicalRepositoryUrl('https://github.com/Org/Repo/')).toBe(canonical);
    expect(canonicalRepositoryUrl('  https://github.com/org/repo  ')).toBe(canonical);
  });

  it('treats an absent URL as no repository', () => {
    expect(canonicalRepositoryUrl(null)).toBe('');
    expect(canonicalRepositoryUrl(undefined)).toBe('');
    expect(canonicalRepositoryUrl('')).toBe('');
  });
});

describe('createRepositoryCatalog', () => {
  let listRepositories: ReturnType<typeof vi.fn>;
  let listRepositoryBranches: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    listRepositories = vi.fn().mockResolvedValue({
      items: [
        repositoryFixture({
          id: 'repo-beta',
          displayName: 'org/beta',
          remoteUrl: 'https://github.com/org/beta',
          lastUsedAt: '2026-01-01T00:00:00Z',
        }),
        repositoryFixture({
          id: 'repo-alpha',
          displayName: 'org/alpha',
          remoteUrl: 'https://github.com/org/alpha',
          lastUsedAt: '2026-06-01T00:00:00Z',
        }),
      ],
      pagination: { page: 1, perPage: 2, total: 2, totalPages: 1 },
    });
    listRepositoryBranches = vi.fn().mockResolvedValue({
      repositoryId: 'repo-alpha',
      branches: [
        { name: 'zeta', isDefault: false },
        { name: 'develop', isDefault: false },
        { name: 'trunk', isDefault: true },
      ],
    });
  });

  const harness = () => mountCatalog({ listRepositories, listRepositoryBranches });

  it('publishes the indexed repositories most-recently-used first', async () => {
    const { catalog, dispose } = harness();
    await settle();

    // `lastUsedAt` descending — the PRD's "Recent repositories: Quick access to
    // recently used repos".
    expect(catalog.repositories().map(repository => repository.id)).toEqual([
      'repo-alpha',
      'repo-beta',
    ]);
    dispose();
  });

  it('resolves a repository whose URL differs only by a .git suffix', async () => {
    const { catalog, dispose } = harness();
    await settle();

    expect(catalog.repositoryForUrl('https://github.com/org/alpha.git')?.id).toBe('repo-alpha');
    dispose();
  });

  it('debounces the branch fetch and caches it per repository', async () => {
    const { catalog, timers, dispose } = harness();
    await settle();

    catalog.ensureBranches('https://github.com/org/alpha');
    // Nothing has gone out yet: the fetch waits for the debounce window.
    expect(listRepositoryBranches).not.toHaveBeenCalled();
    expect(catalog.branchLoadStatusFor('https://github.com/org/alpha').state).toBe('loading');

    // A burst of requests inside the window collapses into one fetch.
    catalog.ensureBranches('https://github.com/org/alpha');
    catalog.ensureBranches('https://github.com/org/alpha');
    expect(timers.pending()).toBe(1);

    timers.flush();
    await settle();

    expect(listRepositoryBranches).toHaveBeenCalledTimes(1);
    expect(listRepositoryBranches).toHaveBeenCalledWith('repo-alpha', {});
    expect(catalog.branchLoadStatusFor('https://github.com/org/alpha').state).toBe('loaded');

    // Cached: asking again issues no further request.
    catalog.ensureBranches('https://github.com/org/alpha');
    expect(timers.pending()).toBe(0);
    timers.flush();
    await settle();
    expect(listRepositoryBranches).toHaveBeenCalledTimes(1);
    dispose();
  });

  it('orders branches with the default branch first and honours the server flag', async () => {
    const { catalog, timers, dispose } = harness();
    await settle();

    catalog.ensureBranches('https://github.com/org/alpha');
    timers.flush();
    await settle();

    // `trunk` is neither main nor master, so only the server's `isDefault` can
    // identify it — the name-based heuristic would have picked `develop`.
    expect(catalog.defaultBranchFor('https://github.com/org/alpha')).toBe('trunk');
    expect(catalog.branchesFor('https://github.com/org/alpha')).toEqual([
      'trunk',
      'develop',
      'zeta',
    ]);
    dispose();
  });

  it('refreshes a repository, coalescing a burst of refreshes into one fetch', async () => {
    const { catalog, timers, dispose } = harness();
    await settle();

    catalog.ensureBranches('https://github.com/org/alpha');
    timers.flush();
    await settle();
    expect(listRepositoryBranches).toHaveBeenCalledTimes(1);

    listRepositoryBranches.mockResolvedValue({
      repositoryId: 'repo-alpha',
      branches: [{ name: 'main', isDefault: true }],
    });

    catalog.refreshBranches('https://github.com/org/alpha');
    catalog.refreshBranches('https://github.com/org/alpha');
    catalog.refreshBranches('https://github.com/org/alpha');
    expect(timers.pending()).toBe(1);

    timers.flush();
    await settle();

    expect(listRepositoryBranches).toHaveBeenCalledTimes(2);
    expect(catalog.branchesFor('https://github.com/org/alpha')).toEqual(['main']);
    expect(catalog.defaultBranchFor('https://github.com/org/alpha')).toBe('main');
    dispose();
  });

  it('keeps per-repository branch lists independent', async () => {
    listRepositoryBranches.mockImplementation((repositoryId: string) =>
      Promise.resolve({
        repositoryId,
        branches:
          repositoryId === 'repo-alpha'
            ? [{ name: 'main', isDefault: true }]
            : [
                { name: 'main', isDefault: true },
                { name: 'release/1.0', isDefault: false },
              ],
      }),
    );
    const { catalog, timers, dispose } = harness();
    await settle();

    catalog.ensureBranches('https://github.com/org/alpha');
    catalog.ensureBranches('https://github.com/org/beta');
    timers.flush();
    await settle();

    expect(catalog.branchesFor('https://github.com/org/alpha')).toEqual(['main']);
    expect(catalog.branchesFor('https://github.com/org/beta')).toEqual(['main', 'release/1.0']);
    dispose();
  });

  it('reports a branch-fetch failure as an error state instead of throwing', async () => {
    const onError = vi.fn();
    listRepositoryBranches.mockRejectedValue(new Error('upstream unavailable'));
    const timers = createManualTimers();
    let catalog!: RepositoryCatalog;
    let dispose!: () => void;
    createRoot(disposeRoot => {
      dispose = disposeRoot;
      catalog = createRepositoryCatalog({
        client: { listRepositories, listRepositoryBranches },
        timers,
        onError,
      });
    });
    await settle();

    catalog.ensureBranches('https://github.com/org/alpha');
    timers.flush();
    await settle();

    const status = catalog.branchLoadStatusFor('https://github.com/org/alpha');
    expect(status.state).toBe('error');
    expect(status.message).toBe('upstream unavailable');
    expect(catalog.branchesFor('https://github.com/org/alpha')).toEqual([]);
    expect(onError).toHaveBeenCalled();
    dispose();
  });

  it('degrades to an empty catalog when the repository listing fails', async () => {
    const onError = vi.fn();
    const failing = vi.fn().mockRejectedValue(new Error('no repository index'));
    const { catalog, dispose } = mountCatalog(
      { listRepositories: failing, listRepositoryBranches },
      onError,
    );
    await settle();

    expect(catalog.repositories()).toEqual([]);
    expect(onError).toHaveBeenCalled();
    dispose();
  });

  it('makes no branch request for a repository the service has not indexed', async () => {
    const { catalog, timers, dispose } = harness();
    await settle();

    catalog.ensureBranches('https://github.com/org/unknown');
    catalog.ensureBranches(null);
    timers.flush();
    await settle();

    expect(listRepositoryBranches).not.toHaveBeenCalled();
    expect(catalog.branchesFor('https://github.com/org/unknown')).toEqual([]);
    // Mirrors `BranchSelectorVM.emptyStateMessage` for an unlinked repository.
    expect(catalog.branchLoadStatusFor(null)).toEqual({
      state: 'idle',
      message: 'Select a repository first',
    });
    dispose();
  });

  it('threads the tenant/project scope onto both listings', async () => {
    const timers = createManualTimers();
    let catalog!: RepositoryCatalog;
    let dispose!: () => void;
    createRoot(disposeRoot => {
      dispose = disposeRoot;
      catalog = createRepositoryCatalog({
        client: { listRepositories, listRepositoryBranches },
        timers,
        scope: () => ({ tenantId: 'org-7', projectId: 'proj-9' }),
      });
    });
    await settle();

    expect(listRepositories).toHaveBeenCalledWith({ tenantId: 'org-7', projectId: 'proj-9' });

    catalog.ensureBranches('https://github.com/org/alpha');
    timers.flush();
    await settle();

    expect(listRepositoryBranches).toHaveBeenCalledWith('repo-alpha', {
      tenantId: 'org-7',
      projectId: 'proj-9',
    });
    dispose();
  });

  it('cancels pending debounce timers on dispose', async () => {
    const { catalog, timers, dispose } = harness();
    await settle();

    catalog.ensureBranches('https://github.com/org/alpha');
    expect(timers.pending()).toBe(1);

    catalog.dispose();
    expect(timers.pending()).toBe(0);
    timers.flush();
    await settle();
    expect(listRepositoryBranches).not.toHaveBeenCalled();
    dispose();
  });
});
