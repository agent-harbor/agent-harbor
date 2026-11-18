/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The new-conversation page (specs/WebUI-PRD.md, WHOME-AREQ1): `HomePageView`
 * driven by `createHomePageVM` over the services of `useHomeServices`
 * (WTA-AREQ3/4). It becomes `/` when `HOME_IS_ROOT` is set
 * (pages/home/config.ts).
 */

import { HomePageView } from '../../pages/home/HomePageView';
import { createHomePageVM } from '../../pages/home/home-page-vm';
import { useHomeServices } from '../../pages/home/services-context';

export default function Home() {
  return (
    <HomePageView vm={createHomePageVM(useHomeServices(), { conversationId: () => undefined })} />
  );
}
