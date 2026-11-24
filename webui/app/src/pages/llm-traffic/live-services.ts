/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The live LLM traffic services (WTA-AREQ4): the REST routes of
 * specs/LLM-Traffic-Visualizer.md through the app's REST client.
 */

import { apiClient } from '../../lib/api.js';
import {
  createApiLlmTrafficServices,
  type LlmTrafficServices,
} from '../../components/llm-traffic/llm-traffic-services';

export function createLiveLlmTrafficServices(): LlmTrafficServices {
  return createApiLlmTrafficServices(apiClient);
}
