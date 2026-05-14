/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  SemanticSearchPanel as SharedSemanticSearchPanel,
  type SemanticSearchPanelProps,
} from '@agent-harbor/webui-shared/components/task-details/SemanticSearchPanel';

import { apiClient } from '../../lib/api.js';

export type { SemanticSearchPanelProps };

export function SemanticSearchPanel(props: SemanticSearchPanelProps) {
  return (
    <SharedSemanticSearchPanel
      {...props}
      getSemanticSearchStatus={props.getSemanticSearchStatus ?? apiClient.getSemanticSearchStatus}
      semanticSearch={props.semanticSearch ?? apiClient.semanticSearch}
    />
  );
}

export default SemanticSearchPanel;
