/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Repository / branch catalog — the "Connected" data layer behind the draft
 * card's repository and branch selectors.
 *
 * `specs/WebUI-PRD.md` §"Branch Selector Details" requires:
 *
 * > - **Dropdown with fuzzy search** using TOM Select (when rendered)
 * > - **Live autocomplete** from git repository
 * > - **Branch caching**: Per-repository branch cache with debounce refresh
 * > - **Default**: Current branch or main/master — applies once a repository is
 * >   selected, not to the repository-free default.
 *
 * and §"Repository Selector Details" requires:
 *
 * > - **Local mode**: Auto-populated from previously used repositories
 * > - **Recent repositories**: Quick access to recently used repos
 *
 * The two ViewModels that model this state already exist —
 * {@link RepositorySelectorVM} and {@link BranchSelectorVM} — and both are
 * documented as pure, framework-free state holders whose fetching is "driven
 * externally (e.g., by a Connected wrapper), with results passed back into the
 * ViewModel". This module IS that wrapper: it owns the REST calls, the debounce
 * timers and the SolidJS reactivity, and delegates every decision about
 * ordering, default-branch detection and empty-state text back to the
 * ViewModels.
 *
 * ### Why one BranchSelectorVM per repository
 *
 * `BranchSelectorVM` is defined against a single `repositoryUrl` and carries its
 * own `cachedBranches` map. Rather than driving one instance through
 * `setRepositoryUrl` (which clears the selection as a side effect — wrong here,
 * because each draft card owns its own branch selection), the catalog keeps one
 * instance PER repository. The map of instances is therefore itself the
 * "per-repository branch cache", and each instance supplies that repository's
 * `branches` (default-first sorted), `loadingState` and `emptyStateMessage`
 * without any duplicated logic.
 */

import { createSignal } from 'solid-js';

import { format, t } from '../l10n';

import type {
  RepositoriesListResponse,
  RepositoryBranchesResponse,
} from '@agent-harbor/rest-client';

import {
  BranchSelectorVM,
  sortBranchesWithDefaultFirst,
  type BranchLoadingState,
} from '../viewmodel/branch-selector-vm.js';
import {
  RepositorySelectorVM,
  type SelectorRepository,
} from '../viewmodel/repository-selector-vm.js';

/**
 * The REST surface the catalog needs.
 *
 * Declared structurally rather than importing the concrete client so the
 * catalog stays unit-testable and so either the promise-based `RestClient` or a
 * thin adapter can satisfy it.
 */
export interface RepositoryCatalogClient {
  /** `GET /api/v1/repos` — the repositories the service has indexed. */
  listRepositories(params?: {
    tenantId?: string;
    projectId?: string;
  }): Promise<RepositoriesListResponse>;
  /** `GET /api/v1/repositories/{id}/branches` — live branches from the VCS repo. */
  listRepositoryBranches(
    repositoryId: string,
    params?: { tenantId?: string; projectId?: string },
  ): Promise<RepositoryBranchesResponse>;
}

/** Tenant/project scope threaded onto every catalog request. */
export type RepositoryCatalogScope = { tenantId?: string; projectId?: string };

/**
 * Timer seam so unit tests can drive the debounce deterministically instead of
 * sleeping. Mirrors the `Clock` seam `LiveStore` uses for draft auto-save.
 */
export interface RepositoryCatalogTimers {
  setTimeout(handler: () => void, delayMs: number): unknown;
  clearTimeout(handle: unknown): void;
}

export interface RepositoryCatalogOptions {
  /** REST client used for both listings. */
  client: RepositoryCatalogClient;
  /**
   * Current tenant/project scope. Read on every request so a scope change is
   * picked up without recreating the catalog.
   *
   * Omitting the scope reads the default tenant, which is how a scoped page
   * silently gets another scope's data — the same failure mode already
   * documented on `LiveStore.refreshDrafts`.
   */
  scope?: () => RepositoryCatalogScope;
  /**
   * Debounce applied to branch (re)fetches, in milliseconds.
   *
   * `specs/WebUI-PRD.md` mandates "debounce refresh" for the
   * per-repository branch cache but does not name an interval for it. 500ms is
   * the WebUI's house debounce, used by every other debounced interaction the
   * PRD DOES quantify — "Auto-save drafts … (debounced, 500ms delay)" and the
   * spec-preview "debounced (500ms) call" — and it is the default of the two
   * existing implementations (`useDraftPromptAutoSave`, `LiveStore.saveDebounceMs`).
   */
  debounceMs?: number;
  /** Timer seam; defaults to the global timers. */
  timers?: RepositoryCatalogTimers;
  /**
   * Reports a failed request. Defaults to a `console.warn`.
   *
   * Failures are deliberately non-fatal: the selectors degrade to their
   * documented empty states rather than taking the dashboard down with them.
   */
  onError?: (error: unknown, context: string) => void;
}

/** Load state plus the ViewModel's own message for a repository's branches. */
export interface BranchLoadStatus {
  state: BranchLoadingState;
  message: string;
}

export interface RepositoryCatalog {
  /**
   * The indexed repositories, most-recently-used first.
   *
   * Reactive: re-reads after `GET /repos` resolves.
   */
  repositories: () => SelectorRepository[];
  /** The indexed repository whose remote URL matches `url`, if any. */
  repositoryForUrl: (url: string | null | undefined) => SelectorRepository | undefined;
  /**
   * Branches known for `url`, default branch first then alphabetical (the
   * ordering `BranchSelectorVM.branches` defines). Empty until loaded.
   */
  branchesFor: (url: string | null | undefined) => string[];
  /** The detected default branch (`main`/`master`/…) for `url`, or null. */
  defaultBranchFor: (url: string | null | undefined) => string | null;
  /** Load state + empty-state message for `url`'s branches. */
  branchLoadStatusFor: (url: string | null | undefined) => BranchLoadStatus;
  /**
   * Requests `url`'s branches unless they are already loading or cached.
   *
   * Safe to call from a reactive effect on every render: it is idempotent and
   * the underlying fetch is debounced.
   */
  ensureBranches: (url: string | null | undefined) => void;
  /**
   * Invalidates `url`'s cached branches and re-requests them (debounced).
   *
   * This is the "debounce refresh" half of the PRD's
   * "Per-repository branch cache with debounce refresh": repeated refresh
   * requests inside the debounce window coalesce into one fetch.
   */
  refreshBranches: (url: string | null | undefined) => void;
  /** Cancels pending timers. Call from `onCleanup`. */
  dispose: () => void;
}

/**
 * Canonicalizes a repository URL for identity comparison.
 *
 * A draft persists whatever URL it was created with, while `GET /repos`
 * serializes a parsed `Url` — so the same repository can legitimately appear as
 * `https://github.com/org/repo`, `https://github.com/org/repo.git` or
 * `https://github.com/org/repo/`. Matching on the raw strings would silently
 * fail to find the repository and leave the branch selector empty, so both
 * sides are reduced to a canonical form first.
 *
 * Exported for unit testing.
 */
export function canonicalRepositoryUrl(url: string | null | undefined): string {
  if (!url) {
    return '';
  }
  return url
    .trim()
    .replace(/\/+$/, '')
    .replace(/\.git$/i, '')
    .toLowerCase();
}

const defaultTimers: RepositoryCatalogTimers = {
  setTimeout: (handler, delayMs) => setTimeout(handler, delayMs),
  clearTimeout: handle => clearTimeout(handle as ReturnType<typeof setTimeout>),
};

/** Maps one `GET /repos` item onto the repository-selector ViewModel's shape. */
function toSelectorRepository(item: RepositoriesListResponse['items'][number]): SelectorRepository {
  const url = item.remoteUrl || item.url || '';
  const name = item.displayName || item.name || url;
  return {
    id: item.id,
    name,
    url,
    ...(item.defaultBranch ? { defaultBranch: item.defaultBranch } : {}),
    // `scmProvider` and the URL make the entry findable by provider name, which
    // is what the PRD's "Dropdown with fuzzy search" needs beyond the label.
    keywords: [item.scmProvider, name.replace(/[^a-z0-9]/gi, '')].filter(
      (keyword): keyword is string => Boolean(keyword),
    ),
  };
}

/**
 * Sorts repositories most-recently-used first.
 *
 * `GET /repos` exposes `lastUsedAt` precisely so clients can offer the PRD's
 * "Recent repositories: Quick access to recently used repos"; entries with no
 * timestamp sort after the dated ones, alphabetically.
 */
function byRecency(items: RepositoriesListResponse['items']): RepositoriesListResponse['items'] {
  return [...items].sort((left, right) => {
    const leftUsed = left.lastUsedAt ?? '';
    const rightUsed = right.lastUsedAt ?? '';
    if (leftUsed !== rightUsed) {
      // Descending: a non-empty timestamp always beats an absent one.
      return rightUsed.localeCompare(leftUsed);
    }
    return (left.displayName || left.name || '').localeCompare(
      right.displayName || right.name || '',
    );
  });
}

/**
 * Creates the repository/branch catalog.
 *
 * Call inside a SolidJS owner (a component body) so the internal signals are
 * disposed with it. The repository listing is requested eagerly, once; branch
 * listings are requested lazily per repository via
 * {@link RepositoryCatalog.ensureBranches}.
 */
export function createRepositoryCatalog(options: RepositoryCatalogOptions): RepositoryCatalog {
  const timers = options.timers ?? defaultTimers;
  const debounceMs = options.debounceMs ?? 500;
  const scope = options.scope ?? (() => ({}));
  const reportError =
    options.onError ??
    ((error: unknown, context: string) => {
      console.warn(`[repository-catalog] ${context}:`, error);
    });

  // Reactive edges over the (deliberately non-reactive) ViewModels. Bumping a
  // counter after a ViewModel mutation invalidates the derived reads below.
  //
  // They are SPLIT on purpose. A single counter would make the repository list
  // recompute on every branch-state transition, so every consumer memo that
  // reads `repositories()` would publish a fresh array each time any
  // repository's branches started or finished loading — churn with no
  // information in it. The repository list changes exactly once (when
  // `GET /repos` resolves), so it gets its own edge.
  const [repositoriesRevision, setRepositoriesRevision] = createSignal(0);
  const [branchesRevision, setBranchesRevision] = createSignal(0);
  const invalidateRepositories = () => setRepositoriesRevision(current => current + 1);
  const invalidateBranches = () => setBranchesRevision(current => current + 1);

  const repositorySelector = new RepositorySelectorVM({
    repositories: [],
    // PRD §"Repository Selector Details": the WebUI dashboard is the local-mode
    // surface — "Auto-populated from previously used repositories". Enterprise
    // mode is a curated workspace-configuration list, which this endpoint is not.
    mode: 'local',
    recentRepositories: [],
    onSelectionChange: () => {
      // Selection lives in the draft (`draft.repo`), not in the catalog; the
      // catalog only supplies the option list. See `DraftContext.changeRepository`.
    },
  });

  /** Per-repository branch state. The map itself is the branch cache. */
  const branchSelectors = new Map<string, BranchSelectorVM>();
  /** Pending debounce timers, keyed by canonical repository URL. */
  const pendingFetches = new Map<string, unknown>();

  const branchSelectorFor = (repository: SelectorRepository): BranchSelectorVM => {
    const key = canonicalRepositoryUrl(repository.url);
    const existing = branchSelectors.get(key);
    if (existing) {
      return existing;
    }
    const created = new BranchSelectorVM({
      repositoryUrl: repository.url,
      onSelectionChange: () => {
        // Same as above: the branch selection is draft state, not catalog state.
      },
    });
    branchSelectors.set(key, created);
    return created;
  };

  const repositoryForUrl = (url: string | null | undefined): SelectorRepository | undefined => {
    const key = canonicalRepositoryUrl(url);
    if (!key) {
      return undefined;
    }
    // Read through the reactive edge so callers re-run once `/repos` resolves.
    repositoriesRevision();
    return repositorySelector.repositories.find(
      candidate => canonicalRepositoryUrl(candidate.url) === key,
    );
  };

  const existingBranchSelector = (url: string | null | undefined): BranchSelectorVM | undefined => {
    const key = canonicalRepositoryUrl(url);
    if (!key) {
      return undefined;
    }
    branchesRevision();
    return branchSelectors.get(key);
  };

  /**
   * Server-declared default branches (`BranchInfo.isDefault`).
   *
   * `BranchSelectorVM`'s `detectDefaultBranch` guesses from the names
   * (`main`/`master`/`develop`/first); when the server tells us which branch is
   * actually HEAD, that fact wins. Keyed by canonical repository URL.
   */
  const defaultBranchOverrides = new Map<string, string>();

  const fetchBranches = async (repository: SelectorRepository): Promise<void> => {
    const selector = branchSelectorFor(repository);
    try {
      const response = await options.client.listRepositoryBranches(repository.id, scope());
      // `setBranches` also detects the default branch, flips the load state to
      // 'loaded' and caches the list on the ViewModel — which is what makes a
      // later `ensureBranches` for the same repository a no-op.
      selector.setBranches(response.branches.map(branch => branch.name));
      // Prefer the server's authoritative default-branch flag over the
      // ViewModel's name-based heuristic when the server actually set one.
      const serverDefault = response.branches.find(branch => branch.isDefault)?.name;
      if (serverDefault) {
        defaultBranchOverrides.set(canonicalRepositoryUrl(repository.url), serverDefault);
      }
    } catch (error) {
      selector.setLoadingState(
        'error',
        error instanceof Error ? error.message : format(t`Failed to load branches`),
      );
      reportError(error, `list branches for ${repository.id}`);
    } finally {
      pendingFetches.delete(canonicalRepositoryUrl(repository.url));
      invalidateBranches();
    }
  };

  const scheduleFetch = (repository: SelectorRepository): void => {
    const key = canonicalRepositoryUrl(repository.url);
    const pending = pendingFetches.get(key);
    if (pending !== undefined) {
      // Coalesce: an in-flight or already-scheduled fetch covers this request.
      return;
    }
    const selector = branchSelectorFor(repository);
    // Show the PRD's loading state immediately; only the network call waits for
    // the debounce window.
    selector.setLoadingState('loading');
    invalidateBranches();
    pendingFetches.set(
      key,
      timers.setTimeout(() => {
        void fetchBranches(repository);
      }, debounceMs),
    );
  };

  const ensureBranches = (url: string | null | undefined): void => {
    const repository = repositoryForUrl(url);
    if (!repository) {
      // Either no repository is selected, or it is not one the service has
      // indexed — there is no id to ask for branches with. The selector shows
      // `BranchSelectorVM.emptyStateMessage` in both cases.
      return;
    }
    const selector = branchSelectorFor(repository);
    if (selector.loadingState !== 'idle') {
      // 'loading' has a fetch in flight; 'loaded'/'error' are already resolved.
      // `refreshBranches` is the way to ask again.
      return;
    }
    scheduleFetch(repository);
  };

  const refreshBranches = (url: string | null | undefined): void => {
    const repository = repositoryForUrl(url);
    if (!repository) {
      return;
    }
    const key = canonicalRepositoryUrl(repository.url);
    const pending = pendingFetches.get(key);
    if (pending !== undefined) {
      // Restart the window so a burst of refreshes issues exactly one fetch,
      // and do so BEFORE the invalidation below so the state stays consistent.
      timers.clearTimeout(pending);
      pendingFetches.delete(key);
    }
    const selector = branchSelectorFor(repository);
    // Drops this repository's cached list and resets it to 'idle'.
    selector.clearCacheForRepository(repository.url);
    defaultBranchOverrides.delete(key);
    scheduleFetch(repository);
  };

  const defaultBranchFor = (url: string | null | undefined): string | null => {
    const selector = existingBranchSelector(url);
    if (!selector) {
      return null;
    }
    const override = defaultBranchOverrides.get(canonicalRepositoryUrl(url));
    if (override && selector.rawBranches.includes(override)) {
      return override;
    }
    return selector.defaultBranch;
  };

  /**
   * Ordering uses the same exported helper `BranchSelectorVM.branches` uses, but
   * against {@link defaultBranchFor} rather than the ViewModel's internal
   * heuristic. Reading `selector.branches` directly would sort by the name-based
   * guess and could therefore disagree with the default this catalog reports —
   * e.g. a repository whose HEAD is `trunk` would list `develop` first.
   */
  const branchesFor = (url: string | null | undefined): string[] => {
    const selector = existingBranchSelector(url);
    if (!selector) {
      return [];
    }
    return sortBranchesWithDefaultFirst(selector.rawBranches, defaultBranchFor(url));
  };

  const branchLoadStatusFor = (url: string | null | undefined): BranchLoadStatus => {
    const selector = existingBranchSelector(url);
    if (!selector) {
      // No repository resolved yet: mirror the ViewModel's own wording for the
      // "no repository linked" case rather than inventing a new string.
      return { state: 'idle', message: format(t`Select a repository first`) };
    }
    return { state: selector.loadingState, message: selector.emptyStateMessage };
  };

  const dispose = (): void => {
    for (const handle of pendingFetches.values()) {
      timers.clearTimeout(handle);
    }
    pendingFetches.clear();
  };

  // Kick off the repository listing. Failures are swallowed into the empty list
  // so a dashboard whose server has no repository index still renders (and still
  // offers the repository-free entry, which the drafts section prepends).
  void (async () => {
    try {
      const response = await options.client.listRepositories(scope());
      const ordered = byRecency(response.items).map(toSelectorRepository);
      repositorySelector.setRepositories(ordered);
    } catch (error) {
      reportError(error, 'list repositories');
    } finally {
      invalidateRepositories();
    }
  })();

  return {
    repositories: () => {
      repositoriesRevision();
      return repositorySelector.repositories;
    },
    repositoryForUrl,
    branchesFor,
    defaultBranchFor,
    branchLoadStatusFor,
    ensureBranches,
    refreshBranches,
    dispose,
  };
}
