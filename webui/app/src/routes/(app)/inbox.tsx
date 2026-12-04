/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/inbox`: every waiting item as a long list of cards, in the server's
 * order (specs/WebUI-PRD.md, WINBOX-AREQ1), reached from the bell's list
 * ("Show all"). `?item=<session id>` focuses an item; the right sidebar shows
 * it. The page is `InboxPageView` over `createInboxPageVM`; this route
 * supplies the services and the router's query.
 */

import { useSearchParams } from '@solidjs/router';

import { InboxPageView } from '../../pages/inbox/InboxPageView';
import { createInboxPageVM } from '../../pages/inbox/inbox-page-vm';
import { useInboxPageServices } from '../../pages/inbox/services-context';

export default function InboxRoute() {
  const [search] = useSearchParams<{ item?: string }>();
  const vm = createInboxPageVM(useInboxPageServices(), {
    item: () => (typeof search.item === 'string' && search.item !== '' ? search.item : undefined),
  });
  return <InboxPageView vm={vm} />;
}
