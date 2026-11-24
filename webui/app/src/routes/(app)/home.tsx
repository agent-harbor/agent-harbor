/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/home`, where the new-conversation page lived before it became `/`
 * (WHOME-AREQ1): old links and bookmarks land on `/`, their query kept.
 */

import { Navigate, useLocation } from '@solidjs/router';

export default function HomeRedirect() {
  const location = useLocation();
  return <Navigate href={`/${location.search}`} />;
}
