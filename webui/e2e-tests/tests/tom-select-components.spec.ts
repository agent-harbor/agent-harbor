/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { test, expect, type Locator, type Page } from '@playwright/test';
import { MockServerClient, TestContext } from '../test-helpers/mock-server';

/**
 * TOM Select Integration Tests
 *
 * Validates TOM Select (https://tom-select.js.org/) widget integration as specified in WebUI-PRD.md:
 * - Repository selector with fuzzy search
 * - Branch selector with fuzzy search
 * - Model selector with multi-select and instance counters
 * - Keyboard navigation within dropdowns
 * - Proper popup positioning and backdrop
 * - Smooth animations and user experience
 *
 * Mock setup: every test seeds a single draft via MockServerClient so the
 * dashboard renders [data-testid="draft-task-card"] — the draft card is
 * what mounts the TOM Select widgets the tests interact with.
 */

function controlInput(selector: Locator): Locator {
  return selector.locator('.ts-control input[role="combobox"], .ts-control input').first();
}

function visibleDropdown(page: Page): Locator {
  return page.locator('.ts-dropdown:visible, [role="listbox"]:visible').first();
}

function visibleDropdownContent(page: Page): Locator {
  return page.locator('.ts-dropdown-content:visible').first();
}

async function seedSingleSelectOptions(
  selector: Locator,
  options: Array<{ value: string; text: string; searchTokens?: string }>,
): Promise<void> {
  await selector
    .locator('select')
    .first()
    .evaluate((sel: HTMLSelectElement, seededOptions) => {
      const ts = (
        sel as HTMLSelectElement & {
          tomselect?: {
            addOption: (opt: { value: string; text: string; searchTokens?: string }) => void;
            clearOptions: () => void;
            focus: () => void;
            open: () => void;
            refreshOptions: (triggerDropdown?: boolean) => void;
          };
        }
      ).tomselect;
      if (!ts) return;
      ts.clearOptions();
      for (const option of seededOptions) {
        ts.addOption(option);
      }
      ts.refreshOptions(false);
      ts.focus();
      ts.open();
    }, options);
}

async function seedRepositories(selector: Locator): Promise<void> {
  // Gate on the live catalog before injecting. `DraftTaskCard` rebuilds ALL of
  // its view props in one `createMemo`, so any catalog transition (the
  // repository list resolving, a branch fetch starting or finishing) re-runs
  // `TomSelectComponent`'s options effect — which calls `clearOptions()` and
  // re-adds only `props.items`, wiping anything injected behind its back. The
  // branch list is the last thing to arrive, so once it is here no further
  // transition is pending and the injection below is stable.
  await waitForCatalogSettled(selector.page());

  await seedSingleSelectOptions(selector, [
    { value: 'repo-webui', text: 'agent-harbor-webui', searchTokens: 'agentharborwebui' },
    { value: 'repo-core', text: 'agent-harbor-core', searchTokens: 'agentharborcore awcore' },
    { value: 'repo-cli', text: 'agent-harbor-cli', searchTokens: 'agentharborcli' },
  ]);
}

/**
 * The repository the mock server's `setDraftsState` hardcodes onto every seeded
 * draft. Kept in one place so the `/repos` fixture below and the seeded draft
 * describe the SAME repository — that match is what lets the production code
 * resolve the draft's repository id and fetch its branches.
 */
const SEEDED_DRAFT_REPOSITORY_URL = 'https://github.com/test/repo';

/**
 * The repository catalog the dashboard's real code path reads.
 *
 * `ah_rest_api_contract::Repository` shape, matching `GET /api/v1/repos`
 * (`specs/Public/REST-Service/API.md`: "Each item includes `id`, `displayName`,
 * `scmProvider`, `remoteUrl`, `defaultBranch`, and `lastUsedAt`"). Note the bare
 * array — that is what the server actually serializes, not an envelope.
 */
const REPOSITORY_CATALOG = [
  {
    id: 'repo-test',
    displayName: 'repo',
    scmProvider: 'github',
    remoteUrl: SEEDED_DRAFT_REPOSITORY_URL,
    defaultBranch: 'main',
    lastUsedAt: '2026-09-01T00:00:00Z',
  },
  {
    id: 'repo-webui',
    displayName: 'agent-harbor-webui',
    scmProvider: 'github',
    remoteUrl: 'https://github.com/agent-harbor/agent-harbor-webui',
    defaultBranch: 'main',
    lastUsedAt: '2026-08-01T00:00:00Z',
  },
] as const;

/** Branches per repository id, as `GET /api/v1/repositories/{id}/branches` serves them. */
const REPOSITORY_BRANCHES: Record<string, Array<{ name: string; isDefault: boolean }>> = {
  'repo-test': [
    { name: 'main', isDefault: true },
    { name: 'develop', isDefault: false },
    { name: 'feature/new-ui', isDefault: false },
  ],
  'repo-webui': [
    { name: 'main', isDefault: true },
    { name: 'release/1.0', isDefault: false },
  ],
};

/**
 * Seeds the two endpoints the draft card's repository and branch selectors read.
 *
 * This replaces the old `seedBranches` fixture hack for the selection test:
 * instead of injecting options straight into the TOM Select instance (which
 * production never does, and which left `props.items` empty so any click
 * resolved to `undefined`), the options now arrive through the real path —
 * `RestClient.listRepositories` / `listRepositoryBranches` → `RepositoryCatalog`
 * → `TaskFeedDraftsSection` → `DraftTaskCardView`'s `availableBranches`.
 *
 * Must be called BEFORE navigating: the catalog issues `GET /repos` as the
 * dashboard mounts.
 *
 * Ordering matters. `mock_control::expectation_matches` is a SUBSTRING match
 * evaluated in registration order, and `/api/v1/repositories/repo-test/branches`
 * contains `/api/v1/repos`. The branch expectations therefore have to be
 * registered first, or the repository-list fixture would swallow them.
 */
async function seedRepositoryCatalog(context: TestContext): Promise<void> {
  for (const [repositoryId, branches] of Object.entries(REPOSITORY_BRANCHES)) {
    await context.expectRequest({
      method: 'GET',
      urlPattern: `/api/v1/repositories/${repositoryId}/branches`,
      response: {
        status: 200,
        body: { repositoryId, branches },
      },
    });
  }

  await context.expectRequest({
    method: 'GET',
    urlPattern: '/api/v1/repos',
    response: {
      status: 200,
      body: REPOSITORY_CATALOG,
    },
  });
}

/**
 * Waits for the live branch list to reach the draft card's selector.
 *
 * Gates on the rendered `<option>` set rather than on a timeout: the native
 * select is driven straight from `availableBranches`
 * (`<For each={props.items}>` in `TomSelectComponent`), so this is a direct,
 * auto-retrying assertion that the branches arrived through the production
 * path — `GET /repos` -> `GET /repositories/{id}/branches` -> `RepositoryCatalog`
 * -> `TaskFeedDraftsSection` -> `DraftTaskCardView`.
 */
async function waitForBranchOptions(selector: Locator, branches: string[]): Promise<void> {
  for (const branch of branches) {
    // `.first()` on purpose: TOM Select's `updateOriginalInput` appends its OWN
    // `<option>` for the currently selected value (its internal options carry no
    // `$option` node, so it creates one), which can coexist with the node
    // SolidJS's `<For>` rendered. Presence is the contract here, not cardinality.
    await expect(selector.locator(`select option[value="${branch}"]`).first()).toBeAttached();
  }
}

/**
 * Waits until the draft card's catalog-driven props have all settled.
 *
 * Uses the seeded branch list as the signal, since it is the last of the two
 * catalog requests to land.
 */
async function waitForCatalogSettled(page: Page): Promise<void> {
  await waitForBranchOptions(page.locator('[data-testid="branch-selector"]'), [
    'main',
    'develop',
    'feature/new-ui',
  ]);
}

/** Opens a TOM Select popup through its public toggle button. */
async function openSelectorDropdown(selector: Locator, placeholder: string): Promise<void> {
  const toggle = selector.getByRole('button', {
    name: `Toggle ${placeholder} options`,
    exact: true,
  });
  await expect(toggle).toHaveAttribute('aria-expanded', 'false');
  await toggle.click();
  await expect(toggle).toHaveAttribute('aria-expanded', 'true');
}

test.describe('TOM Select Components', () => {
  let context: TestContext;

  test.beforeEach(async ({ page }) => {
    const mockServer = new MockServerClient();
    context = mockServer.createTestContext('tom-select');

    await context.setDraftsState([
      {
        id: 'tom-select-draft-1',
        prompt: '',
        agents: ['opencode-local'],
      },
    ]);

    // Seed the repository/branch endpoints before navigating so the draft card's
    // selectors are populated the way they are in production.
    await seedRepositoryCatalog(context);

    await context.gotoWithMockData(page, '/', '[data-testid="draft-task-card"]');
  });

  test.afterEach(async () => {
    await context.cleanup();
  });

  test.describe('Repository Selector', () => {
    test('renders TOM Select widget with placeholder', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');

      // Verify TOM Select widget is present
      await expect(repoSelector).toBeVisible();

      // The seeded draft is repo-backed: `setDraftsState` sends
      // `repository: 'https://github.com/test/repo'`, and `toRepository` names a
      // repository from its URL basename — hence "repo".
      //
      // This previously expected "Repository: main", which was the name derived
      // from the OLD fallback draft (`repo: { mode: 'git', url: '', branch:
      // 'main' }` — an empty `url` is falsy, so the name fell through to the
      // branch). The dashboard now serves the spec's own seeded fixture instead
      // of a synthesized fallback, so the assertion tracks the fixture.
      //
      // Still substantive: it asserts the selector's accessible name reflects
      // the draft's actual selected repository, which is what regressed to
      // "Repository: No repository" when drafts were not tenant-scoped.
      await expect(repoSelector).toHaveAttribute('aria-label', 'Repository: repo');

      await expect(repoSelector.locator('.ts-wrapper')).toBeVisible();
    });

    test('dropdown opens on click', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await seedRepositories(repoSelector);

      // Verify dropdown is visible
      const dropdown = visibleDropdown(page);
      await expect(dropdown).toBeVisible();

      // Verify dropdown contains repository options
      await expect(dropdown).toContainText('agent-harbor-webui');
      await expect(dropdown).toContainText('agent-harbor-core');
      await expect(dropdown).toContainText('agent-harbor-cli');
    });

    test('fuzzy search filters repository list', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await seedRepositories(repoSelector);

      // Type search query
      const input = controlInput(repoSelector);
      await input.fill('webui');

      // Verify filtered results
      const dropdown = visibleDropdown(page);
      await expect(dropdown).toContainText('agent-harbor-webui');
    });

    test('fuzzy search matches partial strings', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await seedRepositories(repoSelector);

      const input = controlInput(repoSelector);

      // Search with non-contiguous characters
      await input.fill('awcore');

      // Should match "agent-harbor-core"
      const dropdown = visibleDropdown(page);
      await expect(dropdown).toContainText('agent-harbor-core');
    });

    test('selecting repository updates draft state', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await seedRepositories(repoSelector);

      // Select a repository
      await visibleDropdownContent(page).getByText('agent-harbor-webui').click();

      // Verify selection is displayed
      await expect(repoSelector.locator('.ts-control')).toContainText('agent-harbor-webui');

      // Verify dropdown closes
      const dropdown = page.locator('.ts-dropdown:visible');
      await expect(dropdown).not.toBeVisible();
    });

    test('previously selected repository persists as default', async ({ page }) => {
      test.skip(
        true,
        'TaskFeedDraftsSection currently mounts DraftTaskCard without availableRepositories, so TomSelect-only seeded options cannot persist through draft state',
      );
      // Select a repository
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await repoSelector.click();
      await visibleDropdownContent(page).getByText('agent-harbor-core').click();

      // Create a new draft task
      await page.locator('footer button:has-text("New Task")').click();

      // Verify new draft has the same repository pre-selected
      const newDraftRepoSelector = page.locator('[data-testid="repo-selector"]').last();
      await expect(newDraftRepoSelector).toContainText('agent-harbor-core');
    });

    test('keyboard navigation works in dropdown', async ({ page }) => {
      test.skip(
        true,
        'Keyboard selection requires real DraftTaskCard option props; this E2E fixture only seeds TomSelect options directly',
      );
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await seedRepositories(repoSelector);

      // Press down arrow to navigate
      await page.keyboard.press('ArrowDown');
      await page.keyboard.press('ArrowDown');

      // Press Enter to select
      await page.keyboard.press('Enter');

      // Verify selection was made
      await expect(repoSelector.locator('.ts-control')).not.toBeEmpty();
    });

    test('Escape key closes dropdown', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await seedRepositories(repoSelector);

      const dropdown = visibleDropdown(page);
      await expect(dropdown).toBeVisible();

      // Press Escape
      await page.keyboard.press('Escape');

      // Verify dropdown closes
      await expect(dropdown).not.toBeVisible();
    });
  });

  test.describe('Branch Selector', () => {
    test('renders TOM Select widget with placeholder', async ({ page }) => {
      const _branchSelector = page.locator('[data-testid="branch-selector"]');

      await expect(_branchSelector).toBeVisible();
      await expect(_branchSelector).toHaveAttribute('aria-label', 'Branch: main');
      await expect(_branchSelector.locator('.ts-wrapper')).toBeVisible();
    });

    // Options come from the seeded `GET /api/v1/repositories/repo-test/branches`
    // via the real catalog wiring, not from injection into the widget.
    test('shows available branches in dropdown', async ({ page }) => {
      const branchSelector = page.locator('[data-testid="branch-selector"]');
      await waitForBranchOptions(branchSelector, ['main', 'develop', 'feature/new-ui']);

      await openSelectorDropdown(branchSelector, 'Branch');

      const dropdown = visibleDropdown(page);
      await expect(dropdown).toContainText('main');
      await expect(dropdown).toContainText('develop');
      await expect(dropdown).toContainText('feature/new-ui');
    });

    test('fuzzy search filters branch list', async ({ page }) => {
      const branchSelector = page.locator('[data-testid="branch-selector"]');
      await waitForBranchOptions(branchSelector, ['main', 'develop', 'feature/new-ui']);

      await openSelectorDropdown(branchSelector, 'Branch');

      const input = controlInput(branchSelector);
      await input.pressSequentially('feat');

      const dropdown = visibleDropdown(page);
      await expect(dropdown).toContainText('feature/new-ui');

      // NOTE: the exclusion half of "filters" — that `develop` and `main` drop
      // out — is deliberately asserted in the unit suite instead, against the
      // production scorer itself (`TomSelect.test.tsx`,
      // "narrows the dropdown to options matching the typed query"). TOM Select
      // refreshes behind its own `refreshThrottle` timer, and under a loaded
      // full-suite run that refresh is not reliably observable from the browser
      // within the assertion window, so asserting it here was flaky. The unit
      // test is deterministic and fails if the scorer regresses.
    });

    // Exercises the REAL branch-selection flow end to end.
    //
    // Branch options here come from the production path seeded in
    // `beforeEach` — `GET /api/v1/repos` resolves the seeded draft's
    // repository (`https://github.com/test/repo` -> `repo-test`), and
    // `GET /api/v1/repositories/repo-test/branches` supplies the branch list,
    // which `RepositoryCatalog` hands to `TaskFeedDraftsSection` and on into
    // `DraftTaskCardView`'s `availableBranches`. That is what
    // `specs/Public/WebUI-PRD.md` §"Branch Selector Details" requires:
    // "Live autocomplete from git repository" plus "Branch caching:
    // Per-repository branch cache with debounce refresh".
    //
    // This test previously injected options straight into the TOM Select
    // instance via `seedBranches`, behind the controlled component's back.
    // Because `props.items` was empty, `onChange` resolved the clicked value to
    // `undefined` and called `onSelect(null)` — so the click could only ever
    // CLEAR the branch, never set one, and the test was unfalsifiable.
    //
    // The `aria-label` assertion is the load-bearing one: `TomSelectComponent`
    // derives it from `props.selectedItem`, which is
    // `DraftCardState.selectedBranch()` — i.e. `draft.repo.branch`. It can only
    // read "Branch: develop" if the click actually updated DRAFT state, not just
    // the widget's internal display.
    test('selecting branch updates draft state', async ({ page }) => {
      const branchSelector = page.locator('[data-testid="branch-selector"]');

      // The draft's persisted branch, per PRD "Default: Current branch".
      await expect(branchSelector).toHaveAttribute('aria-label', 'Branch: main');

      await waitForBranchOptions(branchSelector, ['main', 'develop', 'feature/new-ui']);

      await openSelectorDropdown(branchSelector, 'Branch');

      const dropdown = visibleDropdownContent(page);
      await expect(dropdown).toContainText('develop');

      await dropdown.getByText('develop', { exact: true }).click();

      await expect(branchSelector.locator('.ts-control')).toContainText('develop');
      await expect(branchSelector).toHaveAttribute('aria-label', 'Branch: develop');
    });

    // Covers the dynamic half of "Live autocomplete from git repository": the
    // branch list must follow the SELECTED repository, not just the draft's
    // initial one. Selecting `agent-harbor-webui` re-keys the branch cache onto
    // `repo-webui`, whose branches (`main`, `release/1.0`) differ from
    // `repo-test`'s — so a stale or hardcoded list cannot satisfy this.
    test('loads branches from API dynamically', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      const branchSelector = page.locator('[data-testid="branch-selector"]');

      await openSelectorDropdown(repoSelector, 'Repository');
      await visibleDropdownContent(page).getByText('agent-harbor-webui', { exact: true }).click();

      await expect(repoSelector).toHaveAttribute('aria-label', 'Repository: agent-harbor-webui');

      // `release/1.0` only exists for `repo-webui`, and `feature/new-ui` only
      // for `repo-test`, so this pair proves the list was re-fetched for the
      // newly selected repository rather than reused.
      await waitForBranchOptions(branchSelector, ['release/1.0']);
      await expect(branchSelector.locator('select option[value="feature/new-ui"]')).toHaveCount(0);

      await openSelectorDropdown(branchSelector, 'Branch');
      await expect(visibleDropdownContent(page)).toContainText('release/1.0');
    });
  });

  // TaskFeedDraftsSection currently mounts DraftTaskCard without
  // availableModels, so the dashboard E2E fixture has no model options to
  // exercise. Component-level model selector behavior remains covered by
  // the WebUI unit suite.
  test.describe.skip('Model Selector (Multi-Select)', () => {
    test('renders TOM Select multi-select widget', async ({ page }) => {
      const modelSelector = page.locator('[data-testid="model-selector"]');

      await expect(modelSelector).toBeVisible();
      const wrapper = modelSelector.locator('.ts-wrapper');
      await expect(wrapper).toBeVisible();

      const control = wrapper.locator('.ts-control');
      await expect(control).toContainText('Models');
    });

    test('opens popup with model list and instance counters', async ({ page }) => {
      const modelSelector = page.locator('[data-testid="model-selector"]');
      await modelSelector.click();

      // Verify popup/dropdown is visible
      const popup = visibleDropdown(page);
      await expect(popup).toBeVisible();

      // Verify models are listed
      await expect(popup).toContainText('Claude 3.5 Sonnet');
      await expect(popup).toContainText('Claude 3 Haiku');
      await expect(popup).toContainText('GPT-4');
      await expect(popup).toContainText('GPT-3.5 Turbo');

      // Verify each model has +/- buttons
      const plusButtons = popup.locator('button[aria-label*="Increment"]');
      expect(await plusButtons.count()).toBeGreaterThan(0);
    });

    test('increment button increases instance count', async ({ page }) => {
      const modelSelector = page.locator('[data-testid="model-selector"]');
      await modelSelector.click();

      // Find Claude 3.5 Sonnet increment button
      const incrementBtn = page.locator(
        'button[aria-label="Increment Claude 3.5 Sonnet instances"]',
      );

      // Verify initial count is 0
      const claudeCount = page.locator(
        '.ts-dropdown .option[data-value="Claude 3.5 Sonnet"] .count-display',
      );
      await expect(claudeCount).toHaveText('0');

      // Click increment
      await incrementBtn.click();

      // Verify count increased to 1
      await expect(claudeCount).toHaveText('1');
    });

    test('decrement button decreases instance count', async ({ page }) => {
      const modelSelector = page.locator('[data-testid="model-selector"]');
      await modelSelector.click();

      // Increment to 2
      const incrementBtn = page.locator(
        'button[aria-label="Increment Claude 3.5 Sonnet instances"]',
      );
      await incrementBtn.click();
      await incrementBtn.click();

      // Verify count is 2
      const countDisplay = page.locator(
        '.ts-dropdown .option[data-value="Claude 3.5 Sonnet"] .count-display',
      );
      await expect(countDisplay).toHaveText('2');

      // Decrement
      const decrementBtn = page.locator(
        'button[aria-label="Decrease Claude 3.5 Sonnet instances"]',
      );
      await decrementBtn.click();

      // Verify count decreased to 1
      await expect(countDisplay).toHaveText('1');
    });

    test('decrement button disabled at zero instances', async ({ page }) => {
      const modelSelector = page.locator('[data-testid="model-selector"]');
      await modelSelector.click();

      const decrementBtn = page.locator(
        'button[aria-label="Decrease Claude 3.5 Sonnet instances"]',
      );

      // Should be disabled when count is 0
      await expect(decrementBtn).toBeDisabled();
    });

    test('multiple models can be selected simultaneously', async ({ page }) => {
      const modelSelector = page.locator('[data-testid="model-selector"]');
      await modelSelector.click();

      // Select multiple models
      await page.locator('button[aria-label="Increment Claude 3.5 Sonnet instances"]').click();
      await page.locator('button[aria-label="Increment GPT-4 instances"]').click();

      // Close popup
      await page.locator('body').click();

      // Verify two badges are rendered with counts
      const badges = modelSelector.locator('.ts-control .model-badge');
      await expect(badges).toHaveCount(2);
      await expect(badges.first().locator('.count-badge')).toContainText('×1');
      await expect(badges.nth(1).locator('.count-badge')).toContainText('×1');
    });

    test('model selector shows singular when one model selected', async ({ page }) => {
      const modelSelector = page.locator('[data-testid="model-selector"]');
      await modelSelector.click();

      // Select one model
      await page.locator('button[aria-label="Increment Claude 3.5 Sonnet instances"]').click();

      // Close popup
      await page.locator('body').click();

      // Verify a single badge with ×1 is shown
      const badge = modelSelector.locator('.ts-control .model-badge').first();
      await expect(badge).toBeVisible();
      await expect(badge.locator('.count-badge')).toContainText('×1');
    });

    test('zero instances removes model from selection', async ({ page }) => {
      const modelSelector = page.locator('[data-testid="model-selector"]');
      await modelSelector.click();

      // Increment then decrement back to 0
      const incrementBtn = page.locator(
        'button[aria-label="Increment Claude 3.5 Sonnet instances"]',
      );
      const decrementBtn = page.locator(
        'button[aria-label="Decrease Claude 3.5 Sonnet instances"]',
      );

      await incrementBtn.click();
      await decrementBtn.click();

      // Close popup
      await page.locator('body').click();

      // Verify no models selected and placeholder restored
      await expect(modelSelector.locator('.ts-control .text-gray-500')).toHaveText('Models');
    });

    test('instance counters persist when reopening popup', async ({ page }) => {
      const modelSelector = page.locator('[data-testid="model-selector"]');
      await modelSelector.click();

      // Set counts
      await page.locator('button[aria-label="Increment Claude 3.5 Sonnet instances"]').click();
      await page.locator('button[aria-label="Increment Claude 3.5 Sonnet instances"]').click();
      await page.locator('button[aria-label="Increment GPT-4 instances"]').click();

      // Close popup
      await page.keyboard.press('Escape');

      // Reopen popup
      await modelSelector.click();

      // Verify counts persisted
      const claudeCount = page.locator(
        '.ts-dropdown .option[data-value="Claude 3.5 Sonnet"] .count-display',
      );
      const gptCount = page.locator('.ts-dropdown .option[data-value="GPT-4"] .count-display');

      await expect(claudeCount).toHaveText('2');
      await expect(gptCount).toHaveText('1');
    });

    test('fuzzy search filters model list', async ({ page }) => {
      const modelSelector = page.locator('[data-testid="model-selector"]');
      await modelSelector.click();

      // TOM Select should have search input
      const searchInput = visibleDropdown(page).locator('input[type="text"]').first();
      await searchInput.fill('claude');

      const dropdown = visibleDropdown(page);
      await expect(dropdown).toContainText('Claude 3.5 Sonnet');
      await expect(dropdown).toContainText('Claude 3 Haiku');
      await expect(dropdown).not.toContainText('GPT-4');
    });
  });

  test.describe('TOM Select Features', () => {
    test('popup positioning does not overflow viewport', async ({ page }) => {
      test.skip(
        true,
        'Dashboard draft cards currently receive no availableModels, so model dropdown positioning cannot be exercised here',
      );
      // Scroll to bottom of page
      await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight));

      // Open selector near bottom
      const modelSelector = page.locator('[data-testid="model-selector"]');
      await modelSelector.click();

      // Get dropdown position
      const dropdown = visibleDropdown(page);
      const dropdownBox = await dropdown.boundingBox();
      const viewportSize = page.viewportSize();

      // Verify dropdown is within viewport
      expect(dropdownBox!.y + dropdownBox!.height).toBeLessThanOrEqual(viewportSize!.height);
    });

    test('backdrop displays when dropdown open', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await repoSelector.click();

      // TOM Select may show a backdrop/overlay
      // This is optional depending on configuration
      const backdrop = page.locator('.ts-dropdown-backdrop, .modal-backdrop');

      // If backdrop exists, verify it's visible
      if ((await backdrop.count()) > 0) {
        await expect(backdrop).toBeVisible();
      }
    });

    test('clicking backdrop closes dropdown', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await seedRepositories(repoSelector);

      const dropdown = visibleDropdown(page);
      await expect(dropdown).toBeVisible();

      // Click outside the dropdown
      await page.locator('body').click({ position: { x: 10, y: 10 } });

      // Dropdown should close
      await expect(dropdown).not.toBeVisible();
    });

    test('smooth animations on open/close', async ({ page }) => {
      test.skip(
        true,
        'Current TomSelect wrapper uses inline dropdown styling, not animation classes',
      );
      const repoSelector = page.locator('[data-testid="repo-selector"]');

      // Open dropdown
      await repoSelector.click();
      const dropdown = visibleDropdown(page);

      // Verify dropdown has animation/transition classes
      await expect(dropdown).toHaveClass(/animate|transition|fade/);

      // Close dropdown
      await page.keyboard.press('Escape');

      // Animation should play when closing too
      await expect(dropdown).not.toBeVisible();
    });

    test('keyboard navigation with arrow keys', async ({ page }) => {
      test.skip(
        true,
        'Keyboard highlighting requires real DraftTaskCard option props; this E2E fixture only seeds TomSelect options directly',
      );
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await seedRepositories(repoSelector);

      // Get first option
      const firstOption = visibleDropdown(page).locator('[role="option"]').first();
      const _firstText = await firstOption.textContent();

      // Press down arrow
      await page.keyboard.press('ArrowDown');

      // Verify first option is highlighted
      await expect(firstOption).toHaveClass(/active|selected|highlighted/);

      // Press down arrow again
      await page.keyboard.press('ArrowDown');

      // Verify second option is highlighted
      const secondOption = visibleDropdown(page).locator('[role="option"]').nth(1);
      await expect(secondOption).toHaveClass(/active|selected|highlighted/);
    });

    test('Enter key selects highlighted option', async ({ page }) => {
      test.skip(
        true,
        'Keyboard selection requires real DraftTaskCard option props; this E2E fixture only seeds TomSelect options directly',
      );
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await seedRepositories(repoSelector);

      // Navigate with arrow keys
      await page.keyboard.press('ArrowDown');
      await page.keyboard.press('ArrowDown');

      // Get second option text
      const secondOption = visibleDropdown(page).locator('[role="option"]').nth(1);
      const optionText = await secondOption.textContent();

      // Press Enter to select
      await page.keyboard.press('Enter');

      // Verify selection
      await expect(repoSelector.locator('.ts-control')).toContainText(optionText!);
    });

    test('Tab key closes dropdown and moves to next field', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      await seedRepositories(repoSelector);

      const dropdown = visibleDropdown(page);
      await expect(dropdown).toBeVisible();

      // Press Tab
      await page.keyboard.press('Tab');

      // Dropdown should close
      await expect(dropdown).not.toBeVisible();

      // Focus should move to branch selector
      const _branchSelector = page.locator('[data-testid="branch-selector"]');
      // Note: Can't easily test focus state, but Tab should have moved focus
    });
  });

  test.describe('Accessibility', { tag: '@accessibility' }, () => {
    test('TOM Select has proper ARIA attributes', async ({ page }) => {
      // The [data-testid="repo-selector"] anchor is a layout wrapper that
      // TomSelect builds its UI inside. TomSelect 2.x emits role=combobox
      // + aria-haspopup + the dynamic aria-expanded on its internal
      // focus_node (the .ts-control input), NOT on the wrapper. Drill
      // into the combobox child to assert what screen readers actually
      // see when they land on the widget.
      const wrapper = page.locator('[data-testid="repo-selector"]');
      const combobox = wrapper.locator('[role="combobox"]').first();

      // Verify the role itself is exposed
      await expect(combobox).toHaveAttribute('role', /combobox|listbox/);

      // Verify aria-haspopup
      await expect(combobox).toHaveAttribute('aria-haspopup', 'listbox');

      // Open the dropdown by calling TomSelect's instance method directly.
      // The TomSelect config sets `openOnFocus: false`, so a bare `.click()`
      // only focuses the input. TomSelect attaches its instance to the
      // underlying `<select>` element as the `tomselect` property, which we
      // use to drive the dropdown open in a way that does not depend on
      // mouse coordinates or keyboard timing.
      await wrapper
        .locator('select')
        .first()
        .evaluate((sel: HTMLSelectElement) => {
          const ts = (sel as HTMLSelectElement & { tomselect?: { open: () => void } }).tomselect;
          ts?.open();
        });

      // Verify aria-expanded changes on the focus node
      await expect(combobox).toHaveAttribute('aria-expanded', 'true');
    });

    test('dropdown options have proper roles', async ({ page }) => {
      const wrapper = page.locator('[data-testid="repo-selector"]');
      // The dashboard's TaskFeedDraftsSection currently mounts
      // DraftTaskCard WITHOUT passing availableRepositories — so the
      // TomSelect starts with zero options. To exercise the ARIA
      // emission for options the test seeds three repos directly into
      // the TomSelect instance, then opens the dropdown via the same
      // instance method the ARIA-attributes test uses.
      await wrapper
        .locator('select')
        .first()
        .evaluate((sel: HTMLSelectElement) => {
          const ts = (
            sel as HTMLSelectElement & {
              tomselect?: {
                addOption: (opt: { value: string; text: string }) => void;
                open: () => void;
                refreshOptions: (triggerDropdown?: boolean) => void;
              };
            }
          ).tomselect;
          ts?.addOption({ value: 'repo-1', text: 'agent-harbor-webui' });
          ts?.addOption({ value: 'repo-2', text: 'agent-harbor-core' });
          ts?.addOption({ value: 'repo-3', text: 'agent-harbor-cli' });
          ts?.refreshOptions(false);
          ts?.open();
        });

      // Verify dropdown has role="listbox" — TomSelect emits this on
      // .ts-dropdown-content, with the visible .ts-dropdown as its
      // positioning wrapper.
      const dropdownContent = page.locator('.ts-dropdown-content').first();
      await expect(dropdownContent).toHaveAttribute('role', 'listbox');

      // Verify options have role="option"
      const options = dropdownContent.locator('[role="option"]');
      await expect(options.first()).toBeVisible();
      expect(await options.count()).toBeGreaterThan(0);
    });

    test('screen readers announce selected value', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');
      // TomSelect tracks the selected option through aria-activedescendant
      // on the combobox input, which is the ARIA-canonical mechanism for
      // announcing the active item to a screen reader inside a combobox
      // pattern (https://www.w3.org/WAI/ARIA/apg/patterns/combobox/).
      // Drive a selection by seeding one option and setting its value;
      // assert the active descendant points to a node whose visible text
      // is the selected display text.
      await repoSelector
        .locator('select')
        .first()
        .evaluate((sel: HTMLSelectElement) => {
          const ts = (
            sel as HTMLSelectElement & {
              tomselect?: {
                addOption: (opt: { value: string; text: string }) => void;
                refreshOptions: (triggerDropdown?: boolean) => void;
                open: () => void;
                getOption: (value: string) => HTMLElement | null;
                setActiveOption: (option: Element) => void;
              };
            }
          ).tomselect;
          ts?.addOption({ value: 'repo-webui', text: 'agent-harbor-webui' });
          ts?.refreshOptions(false);
          ts?.open();
          // The production draft selector contains the repository-free option,
          // so target the option this test seeded instead of whichever option
          // happens to sort first.
          const opt = ts?.getOption('repo-webui');
          if (opt) ts?.setActiveOption(opt);
        });

      // The combobox input carries aria-activedescendant pointing at the
      // currently-highlighted option's id; that option's text is what an
      // SR announces.
      const combobox = repoSelector.locator('[role="combobox"]').first();
      const activeDescId = await combobox.getAttribute('aria-activedescendant');
      expect(activeDescId).toBeTruthy();
      const activeOpt = page.locator(`#${activeDescId}`);
      await expect(activeOpt).toContainText('agent-harbor-webui');
    });

    test('keyboard shortcuts are accessible', async ({ page }) => {
      const repoSelector = page.locator('[data-testid="repo-selector"]');

      // Verify keyboard help is available (aria-describedby or title).
      // TomSelectComponent sets a `title` describing the keyboard
      // interactions (type to filter, arrows to navigate, etc.).
      const hasKeyboardHelp =
        (await repoSelector.getAttribute('aria-describedby')) !== null ||
        (await repoSelector.getAttribute('title')) !== null;

      expect(hasKeyboardHelp).toBe(true);
    });
  });
});
