/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/inbox`: every waiting item as a long list of cards, in the server's
 * order (specs/WebUI-PRD.md, WINBOX-REQ1), reached from the bell's list
 * ("Show all"). `?item=<session id>` focuses an item; the right sidebar shows
 * it; `?q=` is the search (tag or session, WINBOX-REQ4). The page is `InboxPageView` over `createInboxPageVM`; this route
 * supplies the services and the router's query.
 */

import { useSearchParams } from '@solidjs/router';

import { InboxPageView } from '../../pages/inbox/InboxPageView';
import { createInboxPageVM } from '../../pages/inbox/inbox-page-vm';
import { useInboxPageServices } from '../../pages/inbox/services-context';

export default function InboxRoute() {
  const [search] = useSearchParams<{ item?: string; q?: string }>();
  const vm = createInboxPageVM(useInboxPageServices(), {
    item: () => (typeof search.item === 'string' && search.item !== '' ? search.item : undefined),
    // The inbox search (WINBOX-REQ4, INBP-14).
    query: () => (typeof search.q === 'string' ? search.q : undefined),
  });
  return <InboxPageView vm={vm} />;
}
