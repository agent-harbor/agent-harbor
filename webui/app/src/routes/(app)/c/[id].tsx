/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A Manager conversation's page (specs/WebUI-Task-Details-Page.md, TDP-AREQ17):
 * the home page with the conversation open.
 */

import { useParams } from '@solidjs/router';

import { HomePageView } from '../../../pages/home/HomePageView';
import { createHomePageVM } from '../../../pages/home/home-page-vm';
import { useHomeServices } from '../../../pages/home/services-context';

export default function ManagerConversationPage() {
  const params = useParams();
  return (
    <HomePageView
      vm={createHomePageVM(useHomeServices(), { conversationId: () => params['id'] || undefined })}
    />
  );
}
