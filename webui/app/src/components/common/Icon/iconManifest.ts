/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export const icon_variants = [
  'arrow-down',
  'book',
  'close',
  'cloud',
  'cpu',
  'folder',
  'minus',
  'models',
  'plus',
] as const;

export type IconVariant = (typeof icon_variants)[number];
