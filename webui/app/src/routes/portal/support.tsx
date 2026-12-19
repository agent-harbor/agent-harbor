/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Portal Support Page
 *
 * Allows tenants to submit support tickets.
 * Provides a form for describing issues and selecting priority.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { PortalSupportPageView } from '../../pages/portal/PortalSupportPageView';

export default function PortalSupportPage() {
  return (
    <>
      <Title>{format(t`Support - Agent Harbor Portal`)}</Title>
      <PortalSupportPageView />
    </>
  );
}
