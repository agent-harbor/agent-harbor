/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Portal Account limits page (`specs/Account-Limits-Dashboard.md` § WebUI
 * dashboard; milestones AL5 and AL11b).
 *
 * Data flow:
 * - On mount it reads `GET /api/v1/account-limits`, then subscribes to
 *   `GET /api/v1/account-limits/events`: the `snapshot` replaces the list,
 *   `window_updated` and `credentials_updated` apply in place, and an update
 *   for an account the list does not hold (a new registry account) re-reads
 *   the list.
 * - While the stream is unavailable (EventSource missing, an error, a closed
 *   connection) the list is re-read every 60 s, and polling stops when the
 *   stream delivers again. A stream the browser gave up on is reopened after
 *   the next successful poll.
 * - A one-second tick re-renders the countdowns against the server's clock
 *   (`serverNowMs`, re-based on every list and event).
 * - A `401 data-auth-required` (this WebUI has not signed in to the daemon,
 *   SDS5) shows the sign-in notice naming `ah webui --open`, never an empty
 *   list. The Electron app's window presents its GUI token instead
 *   (`electron-app/src/main/daemon-ui-token.ts`).
 * - A fragment `#<account_id>` (the Credentials page links each account so,
 *   AL7) marks that account's card and scrolls to it once the list is drawn.
 * - Manual refresh (AL11b): a card's Refresh button posts
 *   `POST /api/v1/account-limits/{account_id}/refresh`, "Refresh all"
 *   `POST /api/v1/account-limits/refresh`, through `refreshAccountLimits`,
 *   which sends `X-AH-Requested-With: webui` (the browser adds
 *   `Sec-Fetch-Site: same-origin` itself; the daemon accepts the session
 *   cookie on these two POSTs only with both, spec § Open Questions 1). The
 *   Electron window's GUI token is attached to the same requests by the main
 *   process. The `202`/`409` and the stream's `refresh_started` /
 *   `refresh_finished` drive each card's button and outcome line
 *   (`RefreshStates` in the view model); the refreshed windows arrive as
 *   `window_updated` and update the meters in place.
 * - Live refresh (AL26): the daemon's staleness trigger (AL25) is the page's
 *   auto-refresh. Every `refresh_started` (the daemon's own too) marks its
 *   card "Refreshing…", `refresh_finished` clears the mark, and
 *   `refresh_recorded` updates the card's last refresh and last fallback. The
 *   page never POSTs a refresh on its own: a POST is an operator's refresh,
 *   outside the trigger's bounds.
 * - Order (AL28): the page opens in the saved sort, or the 5h
 *   underutilization order when none is saved, and saves a new choice in
 *   `localStorage` (`SORT_STORAGE_KEY`), as the theme is kept.
 * - The hub's view (AL41; spec § WebUI dashboard, "The view line"): from
 *   AL40 the daemon's answers are the hub's fleet view, relayed, or its
 *   local copy, and say which in `view`. The page's requests do not change.
 *   The view line follows the list's and the snapshot's `view` and the
 *   stream's `view` event (a fresh `snapshot` follows it).
 *   `device_status_updated` (another device's collector state or refreshes
 *   changed) re-reads the accounts it names and applies their refresh marks
 *   and records in place, one re-read at a time (the events that arrive
 *   meanwhile are re-read together after it, so a burst costs two rounds);
 *   it re-reads the list when it names an account the page does not hold,
 *   or many. While the page shows a named hub's view, a manual refresh's
 *   outcome line waits for the daemon's `refresh_pushed` before it says the
 *   hub has the reading.
 * - One adaptive layout (operator principle of 2026-11-02; spec § WebUI
 *   dashboard, "One adaptive layout"): the page draws the one dashboard in
 *   every data state. Before the first list it is the same table with a
 *   loading placeholder, and after a failed first read an "unavailable"
 *   one under the error banner; there is no separate loading or error
 *   layout. Only the sign-in notice replaces it: without a signed-in
 *   window there is no data to adapt to.
 *
 * The page is pages/account-limits/AccountLimitsPageView over
 * createAccountLimitsPageVM; the route supplies its services
 * (`useAccountLimitsPageServices`) and the location's fragment.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useLocation } from '@solidjs/router';

import { AccountLimitsPageView } from '~/pages/account-limits/AccountLimitsPageView';
import { createAccountLimitsPageVM } from '~/pages/account-limits/account-limits-page-vm';
import { useAccountLimitsPageServices } from '~/pages/account-limits/services-context';

export default function PortalAccountLimitsPage() {
  const location = useLocation();
  const vm = createAccountLimitsPageVM(useAccountLimitsPageServices(), {
    hash: () => location.hash,
  });
  return (
    <>
      <Title>{format(t`Account limits - Agent Harbor Portal`)}</Title>
      <AccountLimitsPageView vm={vm} />
    </>
  );
}
