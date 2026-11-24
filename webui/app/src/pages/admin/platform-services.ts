/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the platform's admin pages (customers, a customer, the executor fleet,
 * revenue) are given (WTA-AREQ4): the admin calls the commercial pages make
 * behind the `@agent-harbor/platform-contract/admin` seam. The live set is
 * the REST client; a story or test supplies a stand-in
 * (`createStandInAdminPlatformApi`, `stand-ins/admin.ts`).
 */

import type { AdminApi } from '@agent-harbor/platform-contract/admin';

export type AdminPlatformApi = AdminApi;
