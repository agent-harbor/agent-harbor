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
import { PortalDocs } from '~/components/portal';

export default function PortalDocsPage() {
  return (
    <>
      <Title>Documentation - Agent Harbor Portal</Title>
      <PortalDocs />
    </>
  );
}
