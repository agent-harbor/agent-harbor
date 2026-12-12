/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Portal Documentation Page
 *
 * Interactive API documentation for tenants.
 * Provides links to OpenAPI specs, SDKs, and quick start guides.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { PortalDocsPageView } from '../../pages/portal/PortalDocsPageView';

export default function PortalDocsPage() {
  return (
    <>
      <Title>{format(t`Documentation - Agent Harbor Portal`)}</Title>
      <PortalDocsPageView />
    </>
  );
}
