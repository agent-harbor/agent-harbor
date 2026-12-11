/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The stand-in services: the one place Storybook and the tests get what a
 * page's ViewModel is given in place of the live services
 * (specs/WebUI-Testing-Architecture.md, WTA-AREQ10). One module per service
 * domain; production never imports any of them (the architecture test
 * `architecture/stand-in-imports.test.ts`).
 *
 * A page story builds its page's services from these factories and passes
 * them through {@link standInServices}, so every asynchronous operation
 * crosses the network profile the Storybook toolbar selects (WTA-AREQ12);
 * under the default profile (Instant) each call returns exactly what the
 * stand-in returned.
 *
 * Recorded and synthetic data the stand-ins replay stays in
 * `stories/fixtures/` (recordings, the generated workspace index, feedback
 * requests and their templates).
 */

import { withNetwork } from './network';

export { HOSTED_CAPABILITIES, LOCAL_CAPABILITIES } from './capabilities';
export { createMockChangesApi } from './changes';
export { createStandInComposerAutocomplete } from './composer-autocomplete';
export { createMockDashboardServices, defaultDashboardFixture } from './dashboard';
export { createFixtureHomeApi } from './home';
export { createFakeInbox, FakeInboxProvider, storyInboxItems } from './inbox';
export { createStandInSearch } from './search';
export { createStandInSessionSearch } from './session-search';
export { createStandInWorkspaceSidebarServices } from './sidebar';
export { createStandInUiActions } from './ui-actions';
export { createMockTaskDetailsServices, defaultTaskDetailsFixture } from './task-details';
export { createStandInThemePreferenceService } from './theme-preference';
export { standInWorkspaceIndexApi } from './workspace-index';
export { createFakeWorkspaceSwitcher } from './workspaces';

/**
 * A page's stand-in services as the page's ViewModel receives them: under the
 * selected network profile. Wrap the whole bundle once, where the story builds
 * the ViewModel, so a service shared by two parts of the page (the home API
 * the page and its sidebar both read) is delayed once per call.
 */
export function standInServices<T extends object>(services: T): T {
  return withNetwork(services);
}
